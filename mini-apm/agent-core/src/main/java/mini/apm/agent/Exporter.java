package mini.apm.agent;

import mini.apm.agent.ExportBuffer.Payload;
import mini.apm.agent.util.Ids;
import mini.apm.agent.util.Json;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.List;
import java.util.concurrent.atomic.AtomicLong;
import java.util.zip.GZIPOutputStream;

/** Single daemon worker, negotiated gzip JSON trace batches, up to three attempts. */
public final class Exporter {

    private static final ThreadLocal<Boolean> IN_EXPORT = ThreadLocal.withInitial(() -> Boolean.FALSE);

    static final int MAX_BATCH_TRACES = 64;
    static final int MAX_BATCH_BYTES = 256 * 1024;
    static final String TRACES = "/v1/traces";
    private static final String BATCH = "X-Mini-Trace-Batch";
    private boolean batchSupported;
    private volatile long batchedTraces;
    private final AgentConfig cfg;
    private final ExportBuffer queue;
    private final AtomicLong seq = new AtomicLong();
    private volatile boolean abort;
    private Thread worker;

    Exporter(AgentConfig cfg) {
        this.cfg = cfg;
        this.queue = new ExportBuffer(cfg.queueCapacity(), cfg.queueBytes());
    }

    void start() {
        worker = new Thread(this::loop, "mini-apm-export");
        worker.setDaemon(true);
        worker.start();
    }

    void enqueueProcessRegistration(String json) {
        queue.offer("/v1/processes", json, false);
    }

    void event(String type, String message) {
        String json = "{\"service\":" + Json.str(cfg.service())
                + ",\"instance\":" + Json.str(Ids.INSTANCE)
                + ",\"language\":\"java\""
                + ",\"timestamp\":" + System.currentTimeMillis()
                + ",\"type\":" + Json.str(type)
                + ",\"message\":" + Json.str(message) + "}";
        queue.offer("/v1/events", json, false);
    }

    void emitMetrics(String json) {
        queue.offer("/v1/metrics", json, false);
    }

    public int traceByteLimit(boolean important) {
        return queue.payloadLimit(important);
    }

    public void enqueueTrace(String json, boolean important) {
        queue.offer(TRACES, json, important);
    }

    ExportBuffer.Stats stats() {
        return queue.stats();
    }

    long batchedTraces() {
        return batchedTraces;
    }

    private void loop() {
        try {
            while (!abort) {
                List<Payload> batch = queue.take(cfg.batchSize(), cfg.flushIntervalMs() / 2,
                        batchSupported ? cfg.traceBatchWaitMs() : 0);
                if (batch.isEmpty()) return;
                boolean fallback = false;
                for (int start = 0; start < batch.size() && !abort;) {
                    int end = batchSupported && !fallback ? groupEnd(batch, start) : start + 1;
                    int status;
                    try {
                        status = sendWithRetry(batch, start, end);
                    } catch (IOException | RuntimeException e) {
                        SimpleLog.debug("export failed: " + e.getClass().getSimpleName());
                        status = 0;
                    }
                    if (end > start + 1 && incompatible(status)) {
                        // Collector may have changed since negotiation. Replay single
                        // payloads without releasing their reservations a second time.
                        fallback = true;
                        batchSupported = false;
                        continue;
                    }
                    boolean sent = status / 100 == 2;
                    // During an outage probe with singles rather than repeatedly losing whole groups.
                    if (!sent) batchSupported = false;
                    if (sent && end > start + 1) batchedTraces += end - start;
                    while (start < end) queue.finish(batch.set(start++, null), sent);
                    if (!sent && !queue.closed()) Thread.sleep(600);
                }
            }
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        }
    }

    static int groupEnd(List<Payload> batch, int start) {
        if (!TRACES.equals(batch.get(start).path())) return start + 1;
        int bytes = 2 + batch.get(start).body().length; // JSON brackets
        int end = start + 1;
        while (end < batch.size() && end - start < MAX_BATCH_TRACES) {
            Payload next = batch.get(end);
            bytes += 1 + next.body().length;
            if (bytes > MAX_BATCH_BYTES || !TRACES.equals(next.path())) break;
            end++;
        }
        return end;
    }

    private static boolean incompatible(int status) {
        return status == 400 || status == 404 || status == 413 || status == 415 || status == 422;
    }

    private int sendWithRetry(List<Payload> batch, int start, int end) throws IOException, InterruptedException {
        boolean grouped = end > start + 1;
        byte[] gz = gzip(batch, start, end);
        int status = 0;
        for (int attempt = 0; attempt < 3 && !abort; attempt++) {
            status = post(batch.get(start).path(), gz, grouped);
            if (status / 100 == 2 || (grouped && incompatible(status)) || queue.closed() || attempt == 2) break;
            Thread.sleep(200L << attempt);
        }
        return status;
    }

    private int post(String path, byte[] gz, boolean grouped) {
        if (IN_EXPORT.get()) return 0;
        IN_EXPORT.set(Boolean.TRUE);
        mini.apm.agent.trace.Tracer.suppress(true); // M3 后自身的 HttpURLConnection 不埋点
        HttpURLConnection c = null;
        try {
            URL u = new URL(cfg.collectorUrl() + path);
            c = (HttpURLConnection) u.openConnection();
            c.setRequestMethod("POST");
            if (cfg.collectorAuthorization() != null) {
                c.setInstanceFollowRedirects(false);
                c.setRequestProperty("Authorization", cfg.collectorAuthorization());
            }
            c.setConnectTimeout(3000);
            c.setReadTimeout(5000);
            c.setDoOutput(true);
            c.setFixedLengthStreamingMode(gz.length);
            c.setRequestProperty("Content-Type", "application/json");
            c.setRequestProperty("Content-Encoding", "gzip");
            if (grouped) c.setRequestProperty(BATCH, "1");
            c.setRequestProperty("X-Mini-Version", "1");
            c.setRequestProperty("X-Mini-Encoding", "gzip");
            c.setRequestProperty("X-Mini-Seq", String.valueOf(seq.incrementAndGet()));
            try (OutputStream os = c.getOutputStream()) {
                os.write(gz);
            }
            int code = c.getResponseCode();
            if (code / 100 == 2) {
                if (TRACES.equals(path)) batchSupported = "1".equals(c.getHeaderField(BATCH));
            } else {
                SimpleLog.debug("collector responded " + code + " for " + path);
            }
            return code;
        } catch (IOException e) {
            SimpleLog.debug("post " + path + " failed: " + e);
            return 0;
        } finally {
            mini.apm.agent.trace.Tracer.suppress(false);
            IN_EXPORT.set(Boolean.FALSE);
            if (c != null) c.disconnect();
        }
    }

    private static byte[] gzip(List<Payload> batch, int start, int end) throws IOException {
        boolean grouped = end > start + 1;
        ByteArrayOutputStream buf = new ByteArrayOutputStream(grouped ? 8192 : batch.get(start).body().length / 2);
        try (GZIPOutputStream gz = new GZIPOutputStream(buf)) {
            if (grouped) gz.write('[');
            for (int i = start; i < end; i++) {
                if (i > start) gz.write(',');
                gz.write(batch.get(i).body());
            }
            if (grouped) gz.write(']');
        }
        return buf.toByteArray();
    }

    /** The shutdown hook never performs network I/O or starts a second sender. */
    void flushAndStop() {
        queue.close();
        if (worker != null) {
            try {
                worker.join(1500);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
            abort = true;
            worker.interrupt();
        }
        ExportBuffer.Stats stats = stats();
        SimpleLog.info("exporter stopped, dropped=" + stats.dropped() + ", pending=" + stats.pending());
    }
}
