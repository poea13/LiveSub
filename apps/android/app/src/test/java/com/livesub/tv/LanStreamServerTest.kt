package com.livesub.tv

import com.livesub.tv.protocol.LanStreamServer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.net.HttpURLConnection
import java.net.URL

class LanStreamServerTest {

    @Test
    fun servesHeadRangeAndRejectsInvalidTokens() {
        val tmp = File.createTempFile("livesub_range_test_", ".mkv")
        val content = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ".toByteArray(Charsets.US_ASCII)
        tmp.writeBytes(content)

        val server = LanStreamServer(preferredPort = 0)
        try {
            val (token, encodedName) = server.registerFile(tmp)
            val streamUrl = server.buildStreamUrl("127.0.0.1", token, encodedName)

            // HEAD returns 200 + Accept-Ranges + exact Content-Length
            val headConn = (URL(streamUrl).openConnection() as HttpURLConnection).apply {
                requestMethod = "HEAD"
                connectTimeout = 3000
                readTimeout = 3000
            }
            assertEquals(200, headConn.responseCode)
            assertEquals("bytes", headConn.getHeaderField("Accept-Ranges"))
            assertEquals(content.size.toString(), headConn.getHeaderField("Content-Length"))
            headConn.disconnect()

            // GET with byte range returns 206 + exact slice
            val rangeConn = (URL(streamUrl).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                setRequestProperty("Range", "bytes=4-11")
                connectTimeout = 3000
                readTimeout = 3000
            }
            assertEquals(206, rangeConn.responseCode)
            assertEquals("bytes 4-11/${content.size}", rangeConn.getHeaderField("Content-Range"))
            val slice = rangeConn.inputStream.readBytes().toString(Charsets.US_ASCII)
            assertEquals("456789AB", slice)
            rangeConn.disconnect()

            // Wrong token returns 404
            val badUrl = server.buildStreamUrl("127.0.0.1", "deadbeef", encodedName)
            val badConn = (URL(badUrl).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 3000
                readTimeout = 3000
            }
            assertEquals(404, badConn.responseCode)
            badConn.disconnect()

            // Unregistered token returns 404
            server.unregisterToken(token)
            val revokedConn = (URL(streamUrl).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 3000
                readTimeout = 3000
            }
            assertEquals(404, revokedConn.responseCode)
            revokedConn.disconnect()

            assertTrue(server.actualPort > 0)
        } finally {
            server.stop()
            tmp.delete()
        }
    }
}
