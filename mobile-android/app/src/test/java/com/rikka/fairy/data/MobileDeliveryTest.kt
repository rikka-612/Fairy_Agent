package com.rikka.fairy.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class MobileDeliveryTest {
    private val card = MobileDelivery(
        id = "one", name = "report.pdf", size = 50, mime = "application/pdf", kind = "file"
    )

    @Test fun savedLocationSurvivesCacheEvictionAndServerRefresh() {
        for (saved in listOf("content://media/external/downloads/42", "/files/Fairy/report.pdf")) {
            val local = card.copy(saved = true, localPath = "/cache/report.pdf", savedLocation = saved)
            val merged = local.mergeRemote(card.copy(caption = "new"))
            assertEquals("new", merged.caption)
            assertEquals(true, merged.saved)
            assertEquals(saved, merged.readableLocation { true })
            assertEquals(saved, merged.readableLocation { it == saved })
            assertEquals("/cache/report.pdf", merged.readableLocation { it != saved })
            assertNull(merged.readableLocation { false })
        }
    }

    @Test fun legacyCardsCanStillUseTheirCache() {
        val legacy = card.copy(saved = true, localPath = "/cache/report.pdf")
        assertEquals(legacy.localPath, legacy.mergeRemote(card).readableLocation { true })
        assertNull(legacy.readableLocation { false })
    }
}
