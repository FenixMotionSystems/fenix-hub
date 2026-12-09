package com.fenixhub.mobile.network

/**
 * A single resolve attempt. Callbacks must check [isCurrent] before acting:
 * once the watchdog (or [ServiceResolveQueue.clear]) abandons it, anything that
 * arrives later belongs to a slot that has already moved on.
 */
internal class ResolveAttempt internal constructor(
    private val isCurrentCheck: () -> Boolean,
    private val finishAction: () -> Unit,
) {
    val isCurrent: Boolean get() = isCurrentCheck()

    /** Releases the slot and starts the next queued resolve. Idempotent. */
    fun finish() = finishAction()
}

/**
 * Serialises NsdManager.resolveService() calls: Android 12+ only allows one
 * resolve at a time.
 *
 * Every attempt is bounded by a watchdog because some OEMs (Huawei EMUI) never
 * deliver `onServiceResolved` nor `onResolveFailed` while the service keeps
 * flapping FOUND/LOST. Without it the in-flight slot would never be released
 * and the queue would stall forever. A service name is also never queued twice:
 * a flapping record emits a new FOUND every second while its resolve is pending.
 *
 * All queue mutations must happen on the same thread; only [ResolveAttempt.isCurrent]
 * may be read from a callback thread.
 */
internal class ServiceResolveQueue<T>(
    private val serviceNameOf: (T) -> String,
    private val timeoutMs: Long,
    private val startResolve: (item: T, attempt: ResolveAttempt) -> Unit,
    private val scheduleTimeout: (delayMs: Long, onTimeout: Runnable) -> Unit,
    private val cancelTimeout: (onTimeout: Runnable) -> Unit,
    private val onTimeout: (item: T) -> Unit = {},
) {
    private val pending = ArrayDeque<T>()
    private var inFlight: T? = null
    @Volatile private var currentToken = 0
    private var scheduledTimeout: Runnable? = null

    /** Queues [item] unless the same service is already pending or in flight. */
    fun enqueue(item: T): Boolean {
        val serviceName = serviceNameOf(item)
        if (inFlight?.let { serviceNameOf(it) == serviceName } == true) return false
        if (pending.any { serviceNameOf(it) == serviceName }) return false
        pending.addLast(item)
        drain()
        return true
    }

    fun clear() {
        pending.clear()
        currentToken += 1
        cancelScheduledTimeout()
        inFlight = null
    }

    private fun drain() {
        if (inFlight != null) return
        val item = pending.removeFirstOrNull() ?: return
        inFlight = item
        val token = ++currentToken
        val attempt = ResolveAttempt(
            isCurrentCheck = { token == currentToken },
            finishAction = { finish(token) },
        )
        val timeout = Runnable {
            if (!attempt.isCurrent) return@Runnable
            onTimeout(item)
            attempt.finish()
        }
        scheduledTimeout = timeout
        scheduleTimeout(timeoutMs, timeout)
        try {
            startResolve(item, attempt)
        } catch (error: Exception) {
            // The caller logs it; the queue must never stay blocked.
            attempt.finish()
        }
    }

    private fun finish(token: Int) {
        if (token != currentToken) return
        currentToken += 1
        cancelScheduledTimeout()
        inFlight = null
        drain()
    }

    private fun cancelScheduledTimeout() {
        scheduledTimeout?.let(cancelTimeout)
        scheduledTimeout = null
    }
}
