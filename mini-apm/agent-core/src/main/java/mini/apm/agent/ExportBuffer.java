package mini.apm.agent;

import mini.apm.agent.util.Json;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.TimeUnit;

import static java.nio.charset.StandardCharsets.UTF_8;

/** One consumer. Budgets cover waiting, drained and retrying payloads until completion. */
final class ExportBuffer {
    record Payload(String path, byte[] body) {}
    record Stats(int pending, int bytes, int peakBytes, long capacityDrops, long oversizeDrops, long sendDrops) {
        long dropped() {
            return capacityDrops + oversizeDrops + sendDrops;
        }
    }

    private final ArrayDeque<Payload> waiting = new ArrayDeque<>();
    private final int capacity;
    private final int byteLimit;
    private final int maxPayload;
    private int pending, bytes, peakBytes;
    private long capacityDrops, oversizeDrops, sendDrops;
    private volatile boolean closed;
    private long firstQueuedNanos;
    private int wakeAt;
    private boolean expedite;

    ExportBuffer(int capacity, int byteLimit) {
        this.capacity = capacity;
        this.byteLimit = byteLimit;
        maxPayload = Math.min(byteLimit, 1024 * 1024);
    }

    void offer(String path, String json, boolean important) {
        int size = Json.utf8Size(json, 0, maxPayload);
        synchronized (this) {
            if (!fits(size, important)) return;
            pending++;
            bytes += size;
            peakBytes = Math.max(peakBytes, bytes);
        }
        // Reserve before allocating. Concurrent application threads cannot
        // all allocate an entire queue budget while the consumer is stalled.
        boolean queued = false;
        try {
            Payload payload = new Payload(path, json.getBytes(UTF_8));
            synchronized (this) {
                if (closed) return;
                waiting.addLast(payload);
                queued = true;
                if (waiting.size() == 1) firstQueuedNanos = System.nanoTime();
                expedite |= important || !Exporter.TRACES.equals(path)
                        || bytes >= Math.min(byteLimit / 2, Exporter.MAX_BATCH_BYTES);
                if (waiting.size() == 1 || (wakeAt > 0 && (expedite || waiting.size() >= wakeAt))) {
                    notifyAll();
                }
            }
        } finally {
            if (!queued) {
                synchronized (this) {
                    pending--;
                    bytes -= size;
                    sendDrops++;
                }
            }
        }
    }

    int payloadLimit(boolean important) {
        return Math.min(maxPayload, important ? byteLimit : byteLimit - byteLimit / 8);
    }

    private boolean fits(int size, boolean important) {
        if (closed) return false;
        if (size > maxPayload) {
            oversizeDrops++;
            return false;
        }
        // Leave 1/8 for error and slow traces. This is part of the same hard
        // budget, not a second queue. Preserve FIFO and never evict an older trace.
        int slots = important ? capacity : capacity - capacity / 8;
        int limit = important ? byteLimit : byteLimit - byteLimit / 8;
        if (pending >= slots || size > limit - bytes) {
            capacityDrops++;
            return false;
        }
        return true;
    }

    List<Payload> take(int batchSize, int idleMs) throws InterruptedException {
        return take(batchSize, idleMs, 0);
    }

    synchronized List<Payload> take(int batchSize, int idleMs, int lingerMs) throws InterruptedException {
        while (waiting.isEmpty() && !closed) wait(idleMs);
        // Only the exporter waits, and time spent sending the previous batch counts.
        if (lingerMs > 0 && !expedite && !closed) {
            wakeAt = Math.min(Math.min(batchSize, Exporter.MAX_BATCH_TRACES), Math.max(1, capacity / 2));
            long deadline = firstQueuedNanos + TimeUnit.MILLISECONDS.toNanos(lingerMs);
            try {
                while (waiting.size() < wakeAt && !expedite && !closed) {
                    long remaining = deadline - System.nanoTime();
                    if (remaining <= 0) break;
                    TimeUnit.NANOSECONDS.timedWait(this, remaining);
                }
            } finally {
                wakeAt = 0;
            }
        }
        int size = Math.min(batchSize, waiting.size());
        List<Payload> batch = new ArrayList<>(size);
        for (int i = 0; i < size; i++) batch.add(waiting.removeFirst());
        // A partially drained queue is already backlogged. Do not linger again.
        expedite = !waiting.isEmpty();
        return batch;
    }

    synchronized void finish(Payload payload, boolean sent) {
        bytes -= payload.body().length;
        pending--;
        if (!sent) sendDrops++;
    }

    synchronized Stats stats() {
        return new Stats(pending, bytes, peakBytes, capacityDrops, oversizeDrops, sendDrops);
    }

    synchronized void close() {
        closed = true;
        notifyAll();
    }

    boolean closed() {
        return closed;
    }
}
