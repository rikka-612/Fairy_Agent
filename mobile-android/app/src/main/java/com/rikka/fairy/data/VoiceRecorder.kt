package com.rikka.fairy.data

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.sqrt

/**
 * Records 16kHz mono 16-bit PCM directly into memory and encodes a standard RIFF WAV buffer
 * compatible with the host's configured speech recognition service (`POST /api/voice/transcribe`).
 */
class VoiceRecorder {
    private val sampleRate = 16000
    private val channelConfig = AudioFormat.CHANNEL_IN_MONO
    private val audioFormat = AudioFormat.ENCODING_PCM_16BIT

    @Volatile
    private var recording = false
    private var thread: Thread? = null
    private var pcmStream: ByteArrayOutputStream? = null

    private val _amplitude = MutableStateFlow(0f)
    val amplitude: StateFlow<Float> = _amplitude

    @SuppressLint("MissingPermission")
    fun start(): Boolean {
        if (recording) return true
        val minBuf = AudioRecord.getMinBufferSize(sampleRate, channelConfig, audioFormat)
        if (minBuf <= 0) return false
        val bufferSize = (minBuf * 2).coerceAtLeast(4096)
        val recorder = AudioRecord(
            MediaRecorder.AudioSource.MIC,
            sampleRate,
            channelConfig,
            audioFormat,
            bufferSize
        )
        if (recorder.state != AudioRecord.STATE_INITIALIZED) {
            recorder.release()
            return false
        }

        val out = ByteArrayOutputStream(sampleRate * 2 * 10)
        pcmStream = out
        recording = true
        _amplitude.value = 0f

        thread = Thread {
            val buf = ShortArray(bufferSize / 2)
            val byteBuf = ByteBuffer.allocate(buf.size * 2).order(ByteOrder.LITTLE_ENDIAN)
            try {
                recorder.startRecording()
                while (recording) {
                    val read = recorder.read(buf, 0, buf.size)
                    if (read > 0) {
                        var sumSq = 0.0
                        byteBuf.clear()
                        for (i in 0 until read) {
                            val s = buf[i]
                            sumSq += (s.toDouble() * s.toDouble())
                            byteBuf.putShort(s)
                        }
                        out.write(byteBuf.array(), 0, read * 2)
                        val rms = sqrt(sumSq / read) / 32768.0
                        val normalized = (rms * 4.5).toFloat().coerceIn(0f, 1f)
                        _amplitude.value = _amplitude.value * 0.45f + normalized * 0.55f
                    }
                }
            } catch (_: Throwable) {
            } finally {
                runCatching { recorder.stop() }
                runCatching { recorder.release() }
                _amplitude.value = 0f
            }
        }.apply {
            name = "FairyVoiceRecorder"
            start()
        }
        return true
    }

    fun stopAndBuildWav(): ByteArray? {
        if (!recording) return null
        recording = false
        runCatching { thread?.join(1200) }
        thread = null
        val pcm = pcmStream?.toByteArray() ?: return null
        pcmStream = null
        if (pcm.size < 3200) return null // < 0.1s
        return wrapWav(pcm, sampleRate, 1, 16)
    }

    fun cancel() {
        recording = false
        runCatching { thread?.join(600) }
        thread = null
        pcmStream = null
        _amplitude.value = 0f
    }

    private fun wrapWav(pcm: ByteArray, sampleRate: Int, channels: Int, bitsPerSample: Int): ByteArray {
        val byteRate = sampleRate * channels * bitsPerSample / 8
        val blockAlign = (channels * bitsPerSample / 8).toShort()
        val dataSize = pcm.size
        val chunkSize = 36 + dataSize

        val header = ByteBuffer.allocate(44).order(ByteOrder.LITTLE_ENDIAN).apply {
            put("RIFF".toByteArray(Charsets.US_ASCII))
            putInt(chunkSize)
            put("WAVE".toByteArray(Charsets.US_ASCII))
            put("fmt ".toByteArray(Charsets.US_ASCII))
            putInt(16) // PCM subchunk1 size
            putShort(1) // PCM format
            putShort(channels.toShort())
            putInt(sampleRate)
            putInt(byteRate)
            putShort(blockAlign)
            putShort(bitsPerSample.toShort())
            put("data".toByteArray(Charsets.US_ASCII))
            putInt(dataSize)
        }.array()

        return ByteArray(44 + dataSize).also {
            System.arraycopy(header, 0, it, 0, 44)
            System.arraycopy(pcm, 0, it, 44, dataSize)
        }
    }
}
