package com.livesub.tv.protocol

import java.io.BufferedReader
import java.io.File
import java.io.InputStreamReader
import java.io.OutputStream
import java.io.RandomAccessFile
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.ServerSocket
import java.net.Socket
import java.net.URLEncoder
import java.security.SecureRandom
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Lightweight zero-dependency HTTP/1.1 Range file server embedded in the TV app.
 * Lets the PC node's `ffmpeg` / `ffprobe` seek directly into huge MKV/MP4 files
 * (e.g. 40 GB Blu-ray REMUX with AC3/DTS/TrueHD) over LAN without configuring SMB
 * or uploading the whole video.
 */
class LanStreamServer(preferredPort: Int = DEFAULT_PORT) {
    private val serverSocket: ServerSocket = try {
        ServerSocket(preferredPort)
    } catch (_: Exception) {
        ServerSocket(0)
    }

    val actualPort: Int = serverSocket.localPort

    private val running = AtomicBoolean(true)
    private val tokens = ConcurrentHashMap<String, File>()
    private val random = SecureRandom()
    private val executor = Executors.newCachedThreadPool { r ->
        Thread(r, "livesub-lan-stream").apply { isDaemon = true }
    }

    init {
        Thread({ acceptLoop() }, "livesub-lan-stream-accept").apply {
            isDaemon = true
            start()
        }
    }

    fun registerFile(file: File): Pair<String, String> {
        val bytes = ByteArray(12)
        random.nextBytes(bytes)
        val token = bytes.joinToString("") { "%02x".format(it) }
        tokens[token] = file
        val encodedName = URLEncoder.encode(file.name.ifBlank { "media.bin" }, "UTF-8")
            .replace("+", "%20")
        return token to encodedName
    }

    fun unregisterToken(token: String) {
        tokens.remove(token)
    }

    fun buildStreamUrl(localIp: String, token: String, encodedFileName: String): String {
        return "http://$localIp:$actualPort/stream/$token/$encodedFileName"
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        tokens.clear()
        runCatching { serverSocket.close() }
        executor.shutdownNow()
    }

    private fun acceptLoop() {
        while (running.get()) {
            val socket = try {
                serverSocket.accept()
            } catch (_: Exception) {
                break
            }
            executor.execute {
                runCatching { handleClient(socket) }
                runCatching { socket.close() }
            }
        }
    }

    private fun handleClient(socket: Socket) {
        socket.soTimeout = 30_000
        socket.tcpNoDelay = true
        val reader = BufferedReader(InputStreamReader(socket.getInputStream(), Charsets.ISO_8859_1))
        val out = socket.getOutputStream()

        val requestLine = reader.readLine() ?: return
        val parts = requestLine.trim().split(" ")
        if (parts.size < 2) {
            sendSimple(out, "400 Bad Request", "Bad Request")
            return
        }
        val method = parts[0].uppercase()
        val rawPath = parts[1].substringBefore('?')

        var rangeHeader: String? = null
        while (true) {
            val line = reader.readLine() ?: break
            if (line.isEmpty()) break
            val idx = line.indexOf(':')
            if (idx > 0 && line.substring(0, idx).equals("Range", ignoreCase = true)) {
                rangeHeader = line.substring(idx + 1).trim()
            }
        }

        if (method != "GET" && method != "HEAD") {
            sendSimple(out, "405 Method Not Allowed", "Method Not Allowed")
            return
        }

        val token = extractToken(rawPath)
        val file = token?.let { tokens[it] }
        if (file == null || !file.exists() || !file.isFile) {
            sendSimple(out, "404 Not Found", "Not Found")
            return
        }

        val totalLen = file.length()
        val mime = guessMime(file.extension)

        var start = 0L
        var end = (totalLen - 1L).coerceAtLeast(0L)
        var isPartial = false

        if (rangeHeader != null && rangeHeader.startsWith("bytes=", ignoreCase = true)) {
            val spec = rangeHeader.substring(6).substringBefore(',').trim()
            val dash = spec.indexOf('-')
            if (dash >= 0) {
                val startStr = spec.substring(0, dash).trim()
                val endStr = spec.substring(dash + 1).trim()
                try {
                    if (startStr.isEmpty() && endStr.isNotEmpty()) {
                        val suffix = endStr.toLong()
                        if (suffix <= 0) {
                            sendRangeNotSatisfiable(out, totalLen)
                            return
                        }
                        start = (totalLen - suffix).coerceAtLeast(0L)
                        end = (totalLen - 1L).coerceAtLeast(0L)
                        isPartial = true
                    } else if (startStr.isNotEmpty()) {
                        start = startStr.toLong()
                        end = if (endStr.isNotEmpty()) {
                            endStr.toLong().coerceAtMost(totalLen - 1L)
                        } else {
                            (totalLen - 1L).coerceAtLeast(0L)
                        }
                        if (start < 0 || start >= totalLen || start > end) {
                            sendRangeNotSatisfiable(out, totalLen)
                            return
                        }
                        isPartial = true
                    }
                } catch (_: NumberFormatException) {
                    sendRangeNotSatisfiable(out, totalLen)
                    return
                }
            }
        }

        val contentLen = if (totalLen == 0L) 0L else (end - start + 1L)
        val headers = buildString {
            append(if (isPartial) "HTTP/1.1 206 Partial Content\r\n" else "HTTP/1.1 200 OK\r\n")
            append("Content-Type: $mime\r\n")
            append("Accept-Ranges: bytes\r\n")
            append("Content-Length: $contentLen\r\n")
            if (isPartial) {
                append("Content-Range: bytes $start-$end/$totalLen\r\n")
            }
            append("Connection: close\r\n\r\n")
        }
        out.write(headers.toByteArray(Charsets.ISO_8859_1))

        if (method == "HEAD" || contentLen <= 0L) {
            out.flush()
            return
        }

        RandomAccessFile(file, "r").use { raf ->
            raf.seek(start)
            val buf = ByteArray(64 * 1024)
            var remaining = contentLen
            while (remaining > 0L && running.get()) {
                val toRead = minOf(buf.size.toLong(), remaining).toInt()
                val n = raf.read(buf, 0, toRead)
                if (n <= 0) break
                out.write(buf, 0, n)
                remaining -= n
            }
        }
        out.flush()
    }

    private fun extractToken(rawPath: String): String? {
        if (!rawPath.startsWith("/stream/")) return null
        val rest = rawPath.removePrefix("/stream/")
        val token = rest.substringBefore('/')
        return token.takeIf { it.isNotEmpty() && it.all { c -> c.isLetterOrDigit() } }
    }

    private fun sendSimple(out: OutputStream, status: String, body: String) {
        val bytes = body.toByteArray(Charsets.UTF_8)
        val resp = "HTTP/1.1 $status\r\nContent-Type: text/plain\r\nContent-Length: ${bytes.size}\r\nConnection: close\r\n\r\n"
        out.write(resp.toByteArray(Charsets.ISO_8859_1))
        out.write(bytes)
        out.flush()
    }

    private fun sendRangeNotSatisfiable(out: OutputStream, totalLen: Long) {
        val resp = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */$totalLen\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        out.write(resp.toByteArray(Charsets.ISO_8859_1))
        out.flush()
    }

    private fun guessMime(ext: String): String = when (ext.lowercase()) {
        "mkv" -> "video/x-matroska"
        "mp4", "m4v" -> "video/mp4"
        "ts", "m2ts" -> "video/mp2t"
        "avi" -> "video/x-msvideo"
        "mov" -> "video/quicktime"
        "webm" -> "video/webm"
        else -> "application/octet-stream"
    }

    companion object {
        const val DEFAULT_PORT = 18770

        fun resolveLocalIpForTarget(targetHost: String, targetPort: Int): String? {
            runCatching {
                DatagramSocket().use { sock ->
                    sock.connect(InetAddress.getByName(targetHost), targetPort)
                    val addr = sock.localAddress
                    if (addr is Inet4Address && !addr.isLoopbackAddress && addr.hostAddress != "0.0.0.0") {
                        return addr.hostAddress
                    }
                }
            }
            return runCatching {
                NetworkInterface.getNetworkInterfaces()?.toList()
                    ?.filter { it.isUp && !it.isLoopback }
                    ?.flatMap { it.inetAddresses.toList() }
                    ?.firstOrNull { it is Inet4Address && !it.isLoopbackAddress && it.isSiteLocalAddress }
                    ?.hostAddress
            }.getOrNull()
        }
    }
}
