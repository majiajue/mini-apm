package mini.apm.agent;

import mini.apm.agent.util.Ids;
import mini.apm.agent.util.Json;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;
import java.util.zip.GZIPOutputStream;

import static java.nio.charset.StandardCharsets.UTF_8;

/**
 * 上报器：有界队列 + 单导出线程 + 批量 gzip POST。
 * 失败重试 3 次（指数退避），超限丢弃并计数。IN_EXPORT 防止探针
 * 自己的 HTTP 请求在 M3 之后被埋点递归捕获。
 */
public final class Exporter {

    private record Payload(String path, String json) {
    }

    private static final ThreadLocal<Boolean> IN_EXPORT = ThreadLocal.withInitial(() -> Boolean.FALSE);

    private final AgentConfig cfg;
    private final LinkedBlockingQueue<Payload> queue;
    private final AtomicLong seq = new AtomicLong();
    private volatile long dropped;
    private volatile boolean running;
    private Thread worker;

    Exporter(AgentConfig cfg) {
        this.cfg = cfg;
        this.queue = new LinkedBlockingQueue<>(cfg.queueCapacity());
    }

    void start() {
        running = true;
        worker = new Thread(this::loop, "mini-apm-export");
        worker.setDaemon(true);
        worker.start();
    }

    void enqueueProcessRegistration(String json) {
        offer(new Payload("/v1/processes", json));
    }

    void event(String type, String message) {
        String json = "{\"service\":" + Json.str(cfg.service())
                + ",\"instance\":" + Json.str(Ids.INSTANCE)
                + ",\"language\":\"java\""
                + ",\"timestamp\":" + System.currentTimeMillis()
                + ",\"type\":" + Json.str(type)
                + ",\"message\":" + Json.str(message) + "}";
        offer(new Payload("/v1/events", json));
    }

    void emitMetrics(String json) {
        offer(new Payload("/v1/metrics", json));
    }

    public void enqueueTrace(String json) {
        offer(new Payload("/v1/traces", json));
    }

    private void offer(Payload p) {
        if (!queue.offer(p)) {
            dropped++;
            if (dropped % 10 == 1) {
                SimpleLog.warn("queue full, dropped payloads so far: " + dropped);
            }
        }
    }

    private void loop() {
        try {
            while (running) {
                Payload first = queue.poll(cfg.flushIntervalMs() / 2, TimeUnit.MILLISECONDS);
                if (first == null) {
                    continue;
                }
                List<Payload> batch = new ArrayList<>();
                batch.add(first);
                queue.drainTo(batch, cfg.batchSize() - 1);
                for (Payload p : batch) {
                    sendWithRetry(p);
                }
            }
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        }
    }

    private void sendWithRetry(Payload p) {
        for (int attempt = 1; attempt <= 3; attempt++) {
            if (post(p.path(), p.json())) {
                return;
            }
            try {
                Thread.sleep(200L * attempt);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return;
            }
        }
        dropped++;
        if (dropped % 10 == 1) {
            SimpleLog.warn("send failed after retries, dropped payloads so far: " + dropped);
        }
    }

    private boolean post(String path, String json) {
        if (IN_EXPORT.get()) {
            return true; // 自己的上报不再进埋点
        }
        IN_EXPORT.set(Boolean.TRUE);
        mini.apm.agent.trace.Tracer.suppress(true); // M3 后自身的 HttpURLConnection 不埋点
        try {
            byte[] gz = gzip(json.getBytes(UTF_8));
            URL u = new URL(cfg.collectorUrl() + path);
            HttpURLConnection c = (HttpURLConnection) u.openConnection();
            c.setRequestMethod("POST");
            if (cfg.collectorAuthorization() != null) {
                c.setInstanceFollowRedirects(false);
                c.setRequestProperty("Authorization", cfg.collectorAuthorization());
            }
            c.setConnectTimeout(3000);
            c.setReadTimeout(5000);
            c.setDoOutput(true);
            c.setRequestProperty("Content-Type", "application/json");
            c.setRequestProperty("Content-Encoding", "gzip");
            c.setRequestProperty("X-Mini-Version", "1");
            c.setRequestProperty("X-Mini-Encoding", "gzip");
            c.setRequestProperty("X-Mini-Seq", String.valueOf(seq.incrementAndGet()));
            try (OutputStream os = c.getOutputStream()) {
                os.write(gz);
            }
            int code = c.getResponseCode();
            c.disconnect();
            if (code / 100 == 2) {
                return true;
            }
            SimpleLog.warn("collector responded " + code + " for " + path);
            return false;
        } catch (IOException e) {
            SimpleLog.debug("post " + path + " failed: " + e);
            return false;
        } finally {
            mini.apm.agent.trace.Tracer.suppress(false);
            IN_EXPORT.set(Boolean.FALSE);
        }
    }

    private static byte[] gzip(byte[] raw) throws IOException {
        ByteArrayOutputStream buf = new ByteArrayOutputStream(raw.length / 2);
        try (GZIPOutputStream gz = new GZIPOutputStream(buf)) {
            gz.write(raw);
        }
        return buf.toByteArray();
    }

    /** 停止导出线程并把剩余数据尽力发出去（shutdown hook 调用）。 */
    void flushAndStop() {
        running = false;
        if (worker != null) {
            worker.interrupt();
            try {
                worker.join(1500);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
        }
        List<Payload> rest = new ArrayList<>();
        queue.drainTo(rest, 200);
        for (Payload p : rest) {
            sendWithRetry(p);
        }
        SimpleLog.info("exporter stopped, dropped total: " + dropped);
    }
}
