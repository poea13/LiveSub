package com.livesub.tv

import com.google.gson.Gson
import com.livesub.tv.protocol.JobInfo
import com.livesub.tv.protocol.NodeBeacon
import com.livesub.tv.protocol.OnlineDownloadResponse
import com.livesub.tv.protocol.OnlineSearchResponse
import com.livesub.tv.protocol.sidecarZhSrtName
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SubNodeProtocolTest {
    private val gson = Gson()

    @Test
    fun parsesRustNodeBeaconAndJobInfo() {
        val beaconJson = """
            {
              "type":"beacon",
              "protocol":"subnode/1",
              "node_id":"pc-demo-1",
              "node_name":"HomePC",
              "node_kind":"pc",
              "http_port":18769,
              "lan_ips":["192.168.2.50"],
              "capabilities":{
                "asr":["qwen3-asr-1.7b-vulkan"],
                "translate":["ollama:gemma4:e2b"],
                "extract_media":true
              },
              "status":"idle",
              "active_job":null
            }
        """.trimIndent()

        val beacon = gson.fromJson(beaconJson, NodeBeacon::class.java)
        assertEquals("beacon", beacon.type)
        assertEquals("subnode/1", beacon.protocol)
        assertEquals("pc", beacon.nodeKind)
        assertEquals(18769, beacon.httpPort)
        assertTrue(beacon.capabilities.extractMedia)
        assertEquals(listOf("qwen3-asr-1.7b-vulkan"), beacon.capabilities.asr)

        val jobJson = """
            {
              "job_id":"job-123-1",
              "title":"Breaking.Bad.S01E01.mkv",
              "mode":"path_auto",
              "stage":"translating",
              "progress":72,
              "detail":"gemma4:e2b 精翻中 6/8",
              "elapsed_ms":3400,
              "subtitle_count":0,
              "sidecar_path":null,
              "error":null
            }
        """.trimIndent()
        val job = gson.fromJson(jobJson, JobInfo::class.java)
        assertEquals("translating", job.stage)
        assertEquals(72, job.progress)
        assertEquals("Breaking.Bad.S01E01.zh.srt", sidecarZhSrtName("Breaking.Bad.S01E01.mkv"))
    }

    @Test
    fun parsesOnlineSubtitleSearchAndDownloadResponses() {
        val searchJson = """
            {
              "ok": true,
              "queries_used": ["The Terminal List S02E01"],
              "items": [
                {
                  "id": "abc",
                  "source": "xunlei",
                  "title": "The.Terminal.List.S02E01.chs&eng.srt",
                  "language_label": "简英双语",
                  "ext": "srt",
                  "download_url": "https://subtitle.v.geilijiasu.com/abc.srt",
                  "is_bilingual": true,
                  "is_zh": true,
                  "score": 152
                }
              ]
            }
        """.trimIndent()
        val search = gson.fromJson(searchJson, OnlineSearchResponse::class.java)
        assertTrue(search.ok)
        assertEquals(1, search.items.size)
        assertTrue(search.items[0].isBilingual)
        assertEquals("简英双语", search.items[0].languageLabel)

        val dlJson = """
            {
              "ok": true,
              "subtitle_count": 642,
              "written_path": "\\\\192.168.1.100\\Share\\disk\\a.zh.srt",
              "smb_written": true,
              "srt_text": null
            }
        """.trimIndent()
        val dl = gson.fromJson(dlJson, OnlineDownloadResponse::class.java)
        assertTrue(dl.ok)
        assertTrue(dl.smbWritten)
        assertEquals(642, dl.subtitleCount)
    }
}
