package com.getrix.orin

import org.junit.Assert.assertEquals
import org.junit.Test

class StorageNamesTest {
    @Test
    fun collectionKindRoutesVideoAndAudio() {
        assertEquals("video", StorageNames.collectionKind("video/mp4"))
        assertEquals("video", StorageNames.collectionKind("video/x-matroska"))
        assertEquals("audio", StorageNames.collectionKind("audio/mpeg"))
        assertEquals("audio", StorageNames.collectionKind("audio/opus"))
        assertEquals("downloads", StorageNames.collectionKind("application/zip"))
        assertEquals("downloads", StorageNames.collectionKind("application/octet-stream"))
    }

    @Test
    fun uniqueNameAppendsCounterBeforeExtension() {
        assertEquals("movie.mkv", StorageNames.uniqueName("movie.mkv", emptySet()))
        assertEquals(
            "movie (1).mkv",
            StorageNames.uniqueName("movie.mkv", setOf("movie.mkv")),
        )
        assertEquals(
            "movie (2).mkv",
            StorageNames.uniqueName("movie.mkv", setOf("movie.mkv", "movie (1).mkv")),
        )
        assertEquals("README (1)", StorageNames.uniqueName("README", setOf("README")))
        assertEquals(
            ".hidden (1)",
            StorageNames.uniqueName(".hidden", setOf(".hidden")),
        )
    }

    @Test
    fun safeRelativeDirStripsTraversal() {
        assertEquals("", StorageNames.safeRelativeDir(""))
        assertEquals("Album/Disc 1", StorageNames.safeRelativeDir("Album/Disc 1"))
        assertEquals("etc", StorageNames.safeRelativeDir("../../etc"))
        assertEquals("a/b", StorageNames.safeRelativeDir("/a//b/"))
        assertEquals("a/b", StorageNames.safeRelativeDir("a\\b"))
        assertEquals("", StorageNames.safeRelativeDir(".."))
    }

    @Test
    fun nameFromTreeIdDecodesProviderIds() {
        assertEquals("Getrix", StorageNames.nameFromTreeId("primary:Download/Getrix"))
        assertEquals("Movies", StorageNames.nameFromTreeId("primary:Movies"))
        assertEquals("Internal storage", StorageNames.nameFromTreeId("primary:"))
        assertEquals("Selected folder", StorageNames.nameFromTreeId(null))
        assertEquals("SD Downloads", StorageNames.nameFromTreeId("1234-5678:SD Downloads"))
    }
}
