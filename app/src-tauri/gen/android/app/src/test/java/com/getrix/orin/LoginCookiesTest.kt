package com.getrix.orin

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LoginCookiesTest {
    @Test
    fun youtubeLoginHarvestsGoogleAndYoutubeHosts() {
        val hosts = LoginCookies.expandHosts(listOf("www.youtube.com", "accounts.google.com"))
        assertTrue("youtube.com" in hosts)
        assertTrue("m.youtube.com" in hosts)
        assertTrue("music.youtube.com" in hosts)
        assertTrue("accounts.google.com" in hosts)
        assertTrue("google.com" in hosts)
    }

    @Test
    fun genericSiteHarvestsWwwAndParentOnly() {
        val hosts = LoginCookies.expandHosts(listOf("login.example.com"))
        assertTrue("login.example.com" in hosts)
        assertTrue("www.login.example.com" in hosts)
        assertTrue("example.com" in hosts)
        assertFalse("com" in hosts)
        assertFalse("youtube.com" in hosts)
    }

    @Test
    fun junkHostsAreDropped() {
        val hosts = LoginCookies.expandHosts(listOf("", "localhost", "EXAMPLE.com."))
        assertTrue("example.com" in hosts)
        assertFalse("localhost" in hosts)
    }
}
