package com.fenixhub.mobile.model

data class Announcement(
    val protocolVersion: Int = 0,
    val groupId: String,
    val contentId: String,
    val deviceName: String,
    val preview: String,
    val contentType: HubContentType,
    val sizeBytes: Long,
    val fileName: String? = null,
    val mimeType: String? = null,
    val sendMode: SendMode,
    val createdAt: Long,
    val port: Int,
    /**
     * Explicit end-of-emission marker. The emitter publishes a short-lived
     * tombstone (`fenixhub-gone-<contentId>`) with this flag set so receivers
     * drop the card at once instead of waiting for the mDNS cache to expire.
     */
    val gone: Boolean = false,
)
