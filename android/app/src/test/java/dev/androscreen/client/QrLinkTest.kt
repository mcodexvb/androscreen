package dev.androscreen.client

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class QrLinkTest {
    private val fp = "ab".repeat(32)

    @Test
    fun parsesThePcAppsLink() {
        val l = QrLink.parse("androscreen://connect?a=192.168.0.204,10.0.0.2&p=27183&n=My%20PC&f=$fp")!!
        assertEquals(listOf("192.168.0.204", "10.0.0.2"), l.addresses)
        assertEquals(27183, l.port)
        assertEquals("My PC", l.name)
        assertEquals(fp, l.fingerprint)
    }

    @Test
    fun rejectsOtherCodes() {
        assertNull(QrLink.parse("https://example.com"))
        assertNull(QrLink.parse("androscreen://connect?a=192.168.0.1&f=short"))
        assertNull(QrLink.parse("androscreen://connect?a=not-an-ip&f=$fp"))
    }
}
