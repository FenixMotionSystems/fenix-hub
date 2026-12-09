package com.fenixhub.mobile.network

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class ServiceResolveQueueTest {

    private val attempts = mutableListOf<String>()
    private val attemptsByService = mutableMapOf<String, ResolveAttempt>()
    private val scheduledTimeouts = mutableMapOf<Runnable, Long>()
    private val timedOut = mutableListOf<String>()
    private lateinit var queue: ServiceResolveQueue<String>

    @Before
    fun setUp() {
        queue = newQueue()
    }

    @Test
    fun `service already in flight or queued is not queued twice`() {
        assertTrue(queue.enqueue("a"))
        assertFalse(queue.enqueue("a"))
        assertTrue(queue.enqueue("b"))
        assertFalse(queue.enqueue("b"))

        // One resolve at a time: b waits for a, but only once.
        assertEquals(listOf("a"), attempts)

        attemptsByService.getValue("a").finish()

        assertEquals(listOf("a", "b"), attempts)
        assertEquals(1, scheduledTimeouts.size)
    }

    @Test
    fun `watchdog frees the queue when resolve never calls back`() {
        queue.enqueue("a")
        queue.enqueue("b")
        assertEquals(listOf("a"), attempts)

        val timeout = scheduledTimeouts.keys.single()
        assertEquals(4_000L, scheduledTimeouts.getValue(timeout))
        timeout.run()

        assertEquals(listOf("a"), timedOut)
        assertEquals(listOf("a", "b"), attempts)
        assertFalse(attemptsByService.getValue("a").isCurrent)
        assertTrue(attemptsByService.getValue("b").isCurrent)
    }

    @Test
    fun `late finish from an abandoned attempt does not start another resolve`() {
        queue.enqueue("a")
        queue.enqueue("b")

        scheduledTimeouts.keys.single().run()
        val abandoned = attemptsByService.getValue("a")
        abandoned.finish()

        assertFalse(abandoned.isCurrent)
        assertEquals(listOf("a", "b"), attempts)
    }

    @Test
    fun `resolve that throws does not stall the queue`() {
        queue = newQueue { serviceName, _ ->
            attempts += serviceName
            throw IllegalStateException("listener already in use")
        }

        queue.enqueue("a")
        queue.enqueue("b")

        assertEquals(listOf("a", "b"), attempts)
        assertTrue(scheduledTimeouts.isEmpty())
    }

    @Test
    fun `finishing before the watchdog cancels the pending timeout`() {
        queue.enqueue("a")
        assertEquals(1, scheduledTimeouts.size)

        attemptsByService.getValue("a").finish()

        assertTrue(scheduledTimeouts.isEmpty())
    }

    @Test
    fun `clear abandons in flight and queued resolves`() {
        queue.enqueue("a")
        queue.enqueue("b")

        queue.clear()

        assertFalse(attemptsByService.getValue("a").isCurrent)
        assertTrue(scheduledTimeouts.isEmpty())

        // A callback arriving after stop() must not resurrect the queue.
        attemptsByService.getValue("a").finish()
        assertEquals(listOf("a"), attempts)
    }

    private fun newQueue(
        resolve: (String, ResolveAttempt) -> Unit = { serviceName, attempt ->
            attempts += serviceName
            attemptsByService[serviceName] = attempt
        },
    ) = ServiceResolveQueue(
        serviceNameOf = { it },
        timeoutMs = 4_000L,
        startResolve = resolve,
        scheduleTimeout = { delayMs, onTimeout -> scheduledTimeouts[onTimeout] = delayMs },
        cancelTimeout = { onTimeout -> scheduledTimeouts.remove(onTimeout) },
        onTimeout = { serviceName -> timedOut += serviceName },
    )
}
