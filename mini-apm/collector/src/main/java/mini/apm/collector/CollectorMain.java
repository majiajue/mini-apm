package mini.apm.collector;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import mini.apm.collector.storage.DuckDbStore;
import mini.apm.collector.storage.StorageException;
import mini.apm.collector.storage.TelemetryStore;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.URLDecoder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.atomic.LongAdder;
import java.util.zip.GZIPInputStream;

/**
 * 收集端：JDK HttpServer + Jackson，无 Web 框架（设计文档 5.7）。
 * 接收 gzip JSON 上报，DuckDB 持久化，提供查询 API 和页面。
 */
public final class CollectorMain {

    private static final ObjectMapper MAPPER = new ObjectMapper();
    private static final LongAdder INGEST_ACCEPTED = new LongAdder();
    private static final LongAdder INGEST_INVALID = new LongAdder();
    private static final LongAdder INGEST_TOO_LARGE = new LongAdder();
    private static final LongAdder INGEST_UNAVAILABLE = new LongAdder();
    private static volatile Store store;

    public static void main(String[] args) throws IOException {
        int port = args.length > 0 ? Integer.parseInt(args[0]) : 7070;
        String dataDir = args.length > 1 ? args[1] : "data";
        String bind = System.getenv().getOrDefault("MINI_BIND_ADDRESS", "0.0.0.0");
        int workers = envInt("MINI_HTTP_WORKERS", 8, 1, 256);
        String backend = System.getenv().getOrDefault("MINI_STORAGE_BACKEND", "embedded");
        boolean quack = switch (backend) {
            case "embedded" -> false;
            case "quack" -> true;
            default -> throw new IllegalArgumentException("MINI_STORAGE_BACKEND must be embedded or quack");
        };
        int maxBodyBytes = envInt("MINI_INGEST_MAX_MIB", quack ? 1 : 8, 1, quack ? 1 : 64) * 1024 * 1024;
        int retentionHours = envInt("MINI_RETENTION_HOURS", 0, 0, 8760);
        DuckDbStore.Settings defaults = DuckDbStore.Settings.defaults();
        var database = new DuckDbStore.Settings(
                envInt("MINI_WRITE_QUEUE_CAPACITY", defaults.queueCapacity(), 1, 100_000),
                envInt("MINI_WRITE_BATCH_SIZE", defaults.batchSize(), 1, 4000),
                envInt("MINI_WRITE_FLUSH_MS", defaults.flushMs(), 0, 1000),
                envInt("MINI_WRITE_TIMEOUT_MS", defaults.writeTimeoutMs(), 100, 60_000),
                envInt("MINI_DUCKDB_THREADS", 0, 0, 128),
                envInt("MINI_DUCKDB_MEMORY_MB", 0, 0, 1_048_576),
                envInt("MINI_DUCKDB_TEMP_LIMIT_MB", 0, 0, 16_777_216));
        HttpServer server = HttpServer.create(new InetSocketAddress(bind, port), 64);
        try {
            store = new Store(quack ? DuckDbStore.remote(database, System.getenv("MINI_QUACK_URI"),
                    System.getenv("MINI_QUACK_EXTENSION_DIR"), System.getenv("MINI_QUACK_TOKEN_FILE"))
                    : new DuckDbStore(Path.of(dataDir, "mini-apm.duckdb"), database));
        } catch (IOException | RuntimeException e) {
            server.stop(0);
            throw e;
        }
        server.createContext("/v1/metrics", ex -> ingest(ex, Store.Type.METRICS, maxBodyBytes));
        server.createContext("/v1/traces", ex -> ingest(ex, Store.Type.TRACES, maxBodyBytes));
        server.createContext("/v1/events", ex -> ingest(ex, Store.Type.EVENTS, maxBodyBytes));
        server.createContext("/v1/processes", ex -> ingest(ex, Store.Type.PROCESSES, maxBodyBytes));
        server.createContext("/api/metrics", CollectorMain::apiMetrics);
        server.createContext("/api/traces", CollectorMain::apiTraces);
        server.createContext("/api/processes", CollectorMain::apiProcesses);
        server.createContext("/api/events", CollectorMain::apiEvents);
        server.createContext("/api/overview", CollectorMain::apiOverview);
        server.createContext("/api/topology", CollectorMain::apiTopology);
        server.createContext("/api/alerts", CollectorMain::apiAlerts);
        server.createContext("/api/system", CollectorMain::apiSystem);
        server.createContext("/", new WwwHandler());
        var executor = new ThreadPoolExecutor(workers, workers, 0, TimeUnit.SECONDS,
                new ArrayBlockingQueue<>(workers * 4), r -> {
                    Thread t = new Thread(r, "mini-collector-http");
                    t.setDaemon(true);
                    return t;
                }, new ThreadPoolExecutor.CallerRunsPolicy());
        server.setExecutor(executor);
        ScheduledExecutorService scheduler = Executors.newSingleThreadScheduledExecutor(r -> {
            Thread t = new Thread(r, "mini-collector-scheduler");
            t.setDaemon(true);
            return t;
        });
        scheduler.scheduleAtFixedRate(() -> {
            try {
                store.evaluateAlerts();
            } catch (Exception e) {
                System.err.println("[mini-collector] alert evaluation failed: " + e.getMessage());
            }
        }, 30, 30, TimeUnit.SECONDS);
        if (retentionHours > 0) {
            scheduler.scheduleAtFixedRate(() -> {
                try {
                    store.purgeOlderThan(System.currentTimeMillis() - retentionHours * 3600_000L);
                } catch (Exception e) {
                    System.err.println("[mini-collector] retention job failed: " + e.getClass().getSimpleName());
                }
            }, 60, 3600, TimeUnit.SECONDS);
        }
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            scheduler.shutdownNow();
            server.stop(2);
            executor.shutdown();
            try {
                store.close();
            } catch (IOException e) {
                System.err.println("[mini-collector] storage close failed: " + e.getMessage());
            }
        }, "mini-collector-shutdown"));
        server.start();
        System.out.println("[mini-collector] listening on " + server.getAddress()
                + (quack ? " (Quack)" : " (DuckDB: " + dataDir + "/mini-apm.duckdb)"));
    }

    // ---- 上报 ----

    private static void ingest(HttpExchange ex, Store.Type type, int maxBodyBytes) throws IOException {
        if (!"POST".equals(ex.getRequestMethod())) {
            respond(ex, 405, "text/plain", "POST only");
            return;
        }
        int status;
        String message;
        try (InputStream in = maybeGzip(ex)) {
            byte[] body = in.readNBytes(maxBodyBytes + 1);
            if (body.length > maxBodyBytes) {
                status = 413;
                message = "payload too large";
            } else {
                JsonNode node = MAPPER.readTree(body);
                if (node == null || node.isNull() || node.isMissingNode()) {
                    throw new IllegalArgumentException("empty body");
                }
                store.add(type, node);
                status = 200;
                message = "ok";
            }
        } catch (StorageException e) {
            status = 503;
            message = "storage unavailable";
        } catch (IOException | IllegalArgumentException e) {
            status = 400;
            message = "bad telemetry payload";
        }
        switch (status) {
            case 200 -> INGEST_ACCEPTED.increment();
            case 400 -> recordRejected(INGEST_INVALID, type, status, "invalid_payload");
            case 413 -> recordRejected(INGEST_TOO_LARGE, type, status, "decoded_size_limit");
            case 503 -> {
                ex.getResponseHeaders().set("Retry-After", "1");
                recordRejected(INGEST_UNAVAILABLE, type, status, "storage_unavailable");
            }
            default -> throw new IllegalStateException("Unexpected ingest status");
        }
        respond(ex, status, "text/plain", message);
    }

    private static void recordRejected(LongAdder counter, Store.Type type, int status, String reason) {
        counter.increment();
        long total = counter.sum();
        if (total == 1 || total % 100 == 0) {
            System.err.printf("[mini-collector] ingest_rejected type=%s status=%d reason=%s total=%d%n",
                    type, status, reason, total);
        }
    }

    private static InputStream maybeGzip(HttpExchange ex) throws IOException {
        InputStream in = ex.getRequestBody();
        String encoding = ex.getRequestHeaders().getFirst("Content-Encoding");
        return "gzip".equalsIgnoreCase(encoding) ? new GZIPInputStream(in) : in;
    }

    // ---- 查询 API ----

    private static void apiMetrics(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        try {
            String service = required(q, "service");
            TelemetryStore.MetricQuery query = new TelemetryStore.MetricQuery(service,
                    text(q, "instance"), longParam(q, "fromMs"), longParam(q, "toMs"),
                    intParam(q, "limit", 200, 0, 20_000));
            if (query.fromMs() != null && query.toMs() != null && query.fromMs() > query.toMs()) {
                throw new IllegalArgumentException("fromMs must be <= toMs");
            }
            respond(ex, 200, "application/json", store.metricsJson(query));
        } catch (IllegalArgumentException e) {
            respond(ex, 400, "text/plain", e.getMessage());
        } catch (StorageException e) {
            respond(ex, 503, "text/plain", "storage unavailable");
        }
    }

    private static void apiTraces(HttpExchange ex) throws IOException {
        String path = ex.getRequestURI().getPath();
        try {
            if ("/api/traces".equals(path)) {
                respond(ex, 200, "application/json", store.tracesJson(traceQuery(query(ex))));
                return;
            }
            String id = path.substring("/api/traces/".length());
            String json = store.traceJson(id);
            if (json == null) {
                respond(ex, 404, "text/plain", "trace not found");
            } else {
                respond(ex, 200, "application/json", json);
            }
        } catch (IllegalArgumentException e) {
            respond(ex, 400, "text/plain", e.getMessage());
        } catch (StorageException e) {
            respond(ex, 503, "text/plain", "storage unavailable");
        }
    }

    private static TelemetryStore.TraceQuery traceQuery(Map<String, String> q) {
        String participantService = text(q, "participantService");
        String participantInstance = text(q, "participantInstance");
        if (participantInstance != null && participantService == null) {
            throw new IllegalArgumentException("participantInstance requires participantService");
        }
        Long minDuration = durationParam(q, "minDurationMs");
        Long maxDuration = durationParam(q, "maxDurationMs");
        if (minDuration != null && maxDuration != null && minDuration > maxDuration) {
            throw new IllegalArgumentException("minDurationMs must be <= maxDurationMs");
        }
        Long from = longParam(q, "fromMicros");
        Long to = longParam(q, "toMicros");
        if (from != null && to != null && from > to) {
            throw new IllegalArgumentException("fromMicros must be <= toMicros");
        }
        return new TelemetryStore.TraceQuery(text(q, "service"), participantService, participantInstance,
                booleanParam(q, "error"), minDuration, maxDuration, from, to,
                text(q, "traceId"), text(q, "q"), intParam(q, "limit", 50, 1, 500), text(q, "cursor"));
    }

    private static void apiProcesses(HttpExchange ex) throws IOException {
        try {
            respond(ex, 200, "application/json", store.processesJson());
        } catch (StorageException e) {
            respond(ex, 503, "text/plain", "storage unavailable");
        }
    }

    private static void apiEvents(HttpExchange ex) throws IOException {
        int limit = intOr(query(ex).get("limit"), 100);
        try {
            respond(ex, 200, "application/json", store.eventsJson(limit));
        } catch (StorageException e) {
            respond(ex, 503, "text/plain", "storage unavailable");
        }
    }

    private static void apiOverview(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        try {
            long now = System.currentTimeMillis();
            long toMs = longParam(q, "toMs") != null ? longParam(q, "toMs") : now;
            long fromMs = longParam(q, "fromMs") != null ? longParam(q, "fromMs") : (toMs - 3600_000L);
            if (fromMs > toMs) {
                throw new IllegalArgumentException("fromMs must be <= toMs");
            }
            respond(ex, 200, "application/json", store.overviewJson(fromMs, toMs, text(q, "service")));
        } catch (IllegalArgumentException e) {
            respond(ex, 400, "text/plain", e.getMessage());
        } catch (StorageException e) {
            respond(ex, 503, "text/plain", "storage unavailable");
        }
    }

    private static void apiTopology(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        try {
            long now = System.currentTimeMillis();
            long toMs = longParam(q, "toMs") != null ? longParam(q, "toMs") : now;
            long fromMs = longParam(q, "fromMs") != null ? longParam(q, "fromMs") : (toMs - 3600_000L);
            if (fromMs > toMs) {
                throw new IllegalArgumentException("fromMs must be <= toMs");
            }
            respond(ex, 200, "application/json", store.topologyJson(fromMs, toMs));
        } catch (IllegalArgumentException e) {
            respond(ex, 400, "text/plain", e.getMessage());
        } catch (StorageException e) {
            respond(ex, 503, "text/plain", "storage unavailable");
        }
    }

    private static void apiAlerts(HttpExchange ex) throws IOException {
        String path = ex.getRequestURI().getPath();
        String method = ex.getRequestMethod();
        try {
            if ("/api/alerts".equals(path) && "GET".equals(method)) {
                Map<String, String> q = query(ex);
                int limit = intParam(q, "limit", 100, 1, 500);
                respond(ex, 200, "application/json", store.alertsJson(limit, text(q, "status"), text(q, "before")));
                return;
            }
            if ("/api/alerts/rules".equals(path) && "POST".equals(method)) {
                JsonNode body = MAPPER.readTree(ex.getRequestBody().readAllBytes());
                String id = store.upsertAlertRule(body);
                respond(ex, 200, "application/json", "{\"id\":\"" + id + "\"}");
                return;
            }
            if (path.startsWith("/api/alerts/rules/") && "DELETE".equals(method)) {
                String id = path.substring("/api/alerts/rules/".length());
                boolean ok = store.deleteAlertRule(id);
                respond(ex, ok ? 200 : 404, "application/json", "{\"deleted\":" + ok + "}");
                return;
            }
            if ("/api/alerts/evaluate".equals(path) && "POST".equals(method)) {
                int triggered = store.evaluateAlerts();
                respond(ex, 200, "application/json", "{\"triggered\":" + triggered + "}");
                return;
            }
            if (path.startsWith("/api/alerts/ack/") && "POST".equals(method)) {
                String id = path.substring("/api/alerts/ack/".length());
                boolean ok = store.ackAlertEvent(id);
                respond(ex, ok ? 200 : 404, "application/json", "{\"acknowledged\":" + ok + "}");
                return;
            }
            respond(ex, 404, "text/plain", "not found");
        } catch (IllegalArgumentException e) {
            respond(ex, 400, "text/plain", e.getMessage());
        } catch (StorageException e) {
            respond(ex, 503, "text/plain", "storage unavailable");
        }
    }

    private static void apiSystem(HttpExchange ex) throws IOException {
        String path = ex.getRequestURI().getPath();
        String method = ex.getRequestMethod();
        try {
            if ("/api/system/status".equals(path) && "GET".equals(method)) {
                var result = MAPPER.readTree(store.systemStatusJson());
                var intake = ((com.fasterxml.jackson.databind.node.ObjectNode) result).putObject("ingest");
                intake.put("accepted", INGEST_ACCEPTED.sum());
                intake.put("invalidPayload", INGEST_INVALID.sum());
                intake.put("payloadTooLarge", INGEST_TOO_LARGE.sum());
                intake.put("storageUnavailable", INGEST_UNAVAILABLE.sum());
                respond(ex, 200, "application/json", result.toString());
                return;
            }
            if ("/api/system/purge".equals(path) && "POST".equals(method)) {
                int hours = intParam(query(ex), "olderThanHours", 168, 1, 8760);
                long deleted = store.purgeOlderThan(System.currentTimeMillis() - hours * 3600_000L);
                respond(ex, 200, "application/json", "{\"deleted\":" + deleted + ",\"olderThanHours\":" + hours + "}");
                return;
            }
            respond(ex, 404, "text/plain", "not found");
        } catch (IllegalArgumentException e) {
            respond(ex, 400, "text/plain", e.getMessage());
        } catch (StorageException e) {
            respond(ex, 503, "text/plain", "storage unavailable");
        }
    }

    // ---- 工具 ----

    static void respond(HttpExchange ex, int code, String contentType, String body) throws IOException {
        byte[] b = body.getBytes(StandardCharsets.UTF_8);
        ex.getResponseHeaders().set("Content-Type", contentType + "; charset=utf-8");
        ex.sendResponseHeaders(code, b.length);
        try (OutputStream os = ex.getResponseBody()) {
            os.write(b);
        }
    }

    static Map<String, String> query(HttpExchange ex) {
        Map<String, String> m = new HashMap<>();
        String raw = ex.getRequestURI().getRawQuery();
        if (raw == null || raw.isEmpty()) {
            return m;
        }
        for (String pair : raw.split("&")) {
            int eq = pair.indexOf('=');
            String k = eq > 0 ? pair.substring(0, eq) : pair;
            String v = eq > 0 ? pair.substring(eq + 1) : "";
            m.put(URLDecoder.decode(k, StandardCharsets.UTF_8), URLDecoder.decode(v, StandardCharsets.UTF_8));
        }
        return m;
    }

    private static String required(Map<String, String> q, String name) {
        String value = text(q, name);
        if (value == null) {
            throw new IllegalArgumentException(name + " required");
        }
        return value;
    }

    private static String text(Map<String, String> q, String name) {
        String value = q.get(name);
        return value == null || value.isBlank() ? null : value;
    }

    private static int intParam(Map<String, String> q, String name, int def, int min, int max) {
        String value = text(q, name);
        if (value == null) {
            return def;
        }
        try {
            int parsed = Integer.parseInt(value);
            if (parsed < min || parsed > max) {
                throw new IllegalArgumentException(name + " must be between " + min + " and " + max);
            }
            return parsed;
        } catch (NumberFormatException e) {
            throw new IllegalArgumentException(name + " must be an integer");
        }
    }

    private static Long longParam(Map<String, String> q, String name) {
        String value = text(q, name);
        if (value == null) {
            return null;
        }
        try {
            return Long.parseLong(value);
        } catch (NumberFormatException e) {
            throw new IllegalArgumentException(name + " must be an integer");
        }
    }

    private static Long durationParam(Map<String, String> q, String name) {
        String value = text(q, name);
        if (value == null) {
            return null;
        }
        try {
            double parsed = Double.parseDouble(value);
            if (!Double.isFinite(parsed) || parsed < 0) {
                throw new IllegalArgumentException(name + " must be >= 0");
            }
            return Math.round(parsed * 1000);
        } catch (NumberFormatException e) {
            throw new IllegalArgumentException(name + " must be a number");
        }
    }

    private static Boolean booleanParam(Map<String, String> q, String name) {
        String value = text(q, name);
        if (value == null) {
            return null;
        }
        if ("true".equalsIgnoreCase(value)) {
            return true;
        }
        if ("false".equalsIgnoreCase(value)) {
            return false;
        }
        throw new IllegalArgumentException(name + " must be true or false");
    }

    private static int envInt(String name, int fallback, int min, int max) {
        String value = System.getenv(name);
        return value == null || value.isBlank() ? fallback
                : intParam(Map.of(name, value.trim()), name, fallback, min, max);
    }

    private static int intOr(String s, int def) {
        try {
            return Integer.parseInt(s);
        } catch (Exception e) {
            return def;
        }
    }

    private CollectorMain() {
    }
}
