package ren.onekb.openuu

internal const val MAX_PENDING_QUEUE_FRAMES = 6

/** Queue callbacks run on the decoder handler. Input and reset can arrive on different threads. */
internal class DecoderInbox<T : Any>(
    private val capacity: Int,
    private val post: (() -> Unit) -> Unit,
    private val onLoss: () -> Unit,
    private val consume: (T) -> Unit
) {
    private val packets = ArrayDeque<T>(capacity)
    private var lost = false
    private var draining = false
    private var generation = 0L

    @Synchronized
    fun submit(packet: T, keyframe: Boolean) {
        if (keyframe || packets.size >= capacity) {
            packets.clear()
            lost = !keyframe
        }
        packets.addLast(packet)
        if (draining) return
        draining = true
        val stream = generation
        post { drain(stream) }
    }

    @Synchronized
    fun reset(clearDecoder: () -> Unit) {
        // An old handler callback may already be draining. It must not process
        // a new window's IDR just before clearDecoder drops its parameter sets.
        generation++
        packets.clear()
        lost = false
        draining = false
        post(clearDecoder)
    }

    @Synchronized
    fun isEmpty(): Boolean = packets.isEmpty()

    private fun drain(stream: Long) {
        while (true) {
            val packet: T
            val resync: Boolean
            synchronized(this) {
                if (stream != generation) return
                if (packets.isEmpty()) {
                    draining = false
                    return
                }
                resync = lost
                lost = false
                packet = packets.removeFirst()
            }
            if (resync) onLoss()
            consume(packet)
        }
    }
}

/** Watch the last successfully queued picture, including a replay before the first live frame. */
internal class DecoderOutputDrain(
    private val schedule: (Long) -> Unit,
    private val cancel: () -> Unit,
    private val drain: () -> Unit,
    private val bumpIdr: (ByteArray) -> Unit,
    private val requestKeyframe: () -> Unit
) {
    private var target = 0L
    private var idr: ByteArray? = null
    private var attempt = 0
    private var requested = false

    fun queued(ptsUs: Long, keyframe: ByteArray?) {
        clearTarget()
        target = ptsUs
        idr = keyframe
        schedule(5L)
    }

    fun rendered(ptsUs: Long) {
        requested = false
        if (ptsUs >= target) clearTarget()
    }

    fun reset() {
        requested = false
        clearTarget()
    }

    private fun clearTarget() {
        if (target != 0L) cancel()
        target = 0L
        idr = null
        attempt = 0
    }

    fun poll() {
        if (target == 0L) return
        drain()
        if (target == 0L) return
        // Some decoders keep a single picture until a second input arrives.
        // Only a self-contained IDR may be repeated. Keep the original PTS
        // as the target so the duplicate cannot start another drain cycle.
        if (attempt == 1 || attempt == 3) idr?.let(bumpIdr)
        if (target == 0L) return
        when (attempt++) {
            0 -> schedule(8L)
            1 -> schedule(14L)
            2 -> schedule(28L)
            3 -> schedule(60L)
            4 -> schedule(120L)
            5 -> schedule(120L)
            else -> {
                clearTarget()
                // A decoder that also stalls on the replacement IDR must
                // not create a continuous stream of keyframe requests.
                if (!requested) {
                    requested = true
                    requestKeyframe()
                }
            }
        }
    }
}
