package mini.apm.agent.trace;

import mini.apm.agent.AgentConfig;
import mini.apm.agent.Exporter;
import mini.apm.agent.SimpleLog;
import mini.apm.agent.util.Ids;
import mini.apm.agent.util.Json;
import mini.apm.agent.util.Reflect;

import java.lang.ref.WeakReference;
import java.net.HttpURLConnection;
import java.time.Instant;
import java.util.ArrayList;
import java.util.WeakHashMap;
import java.util.concurrent.atomic.LongAdder;
import java.util.concurrent.ThreadLocalRandom;

/**
 * 调用上下文（设计文档 5.4）：线程 span 栈 + 入口采样 + trace JSON 构建。
 * 只处理同步调用；跨线程传播在 M5 之后再考虑。
 */
public final class Tracer {

    private static final ThreadLocal<Trace> ACTIVE = new ThreadLocal<>();
    private static final LongAdder TRUNCATED = new LongAdder();
    private static final LongAdder DROPPED = new LongAdder();

    public static long truncatedTraces() { return TRUNCATED.sum(); }
    public static long droppedSpans() { return DROPPED.sum(); }

    // Parents precede children, so any prefix can be exported without orphaning a child.
    private static final class Trace {
        final int limit;
        final ArrayList<Span> spans = new ArrayList<>(4);
        Span current;
        // Never keep the request body or socket alive until the root finishes.
        WeakReference<HttpURLConnection> firstConnection;
        Span firstExit;
        WeakHashMap<HttpURLConnection, Span> otherExits;
        WeakReference<HttpURLConnection> lastSkipped;
        long dropped;

        Trace(AgentConfig config) {
            limit = config == null ? 256 : config.maxSpans();
        }

        Span lookup(HttpURLConnection http) {
            if (firstConnection != null && firstConnection.refersTo(http)) return firstExit;
            return otherExits == null ? null : otherExits.get(http);
        }

        void remember(HttpURLConnection http, Span exit) {
            if (firstConnection == null) {
                firstConnection = new WeakReference<>(http);
                firstExit = exit;
            } else {
                if (otherExits == null) otherExits = new WeakHashMap<>();
                otherExits.put(http, exit);
            }
        }

        boolean admitChild() {
            if (spans.size() < limit) return true;
            dropped++;
            return false;
        }
    }

    private static final ThreadLocal<Boolean> SUPPRESS = ThreadLocal.withInitial(() -> Boolean.FALSE);

    /** Tomcat owns the root when its Valve surrounds this Servlet call. */
    private record ServletCall(Span root, boolean ownsRoot, MdcScope logScope) {}

    /**
     * 墙钟微秒（epoch）：单调钟 + 启动偏移。Node/Python/Java 使用相同的计时方式，
     * 既让跨语言瀑布图共用时间轴，也避免系统校时影响 span 耗时。
     */
    private static final long EPOCH_US_AT_START = epochOffsetMicros();

    private static volatile AgentConfig cfg;
    private static volatile Exporter exporter;

    private Tracer() {
    }

    public static void init(AgentConfig c, Exporter e) {
        cfg = c;
        exporter = e;
    }

    // ---- 导出线程抑制：探针自己的 HTTP 不埋点 ----

    public static void suppress(boolean on) {
        SUPPRESS.set(on);
    }

    public static boolean isSuppressed() {
        return Boolean.TRUE.equals(SUPPRESS.get());
    }

    // ---- 三类埋点入口（由 AgentBridge 调用，均在业务线程）----

    public static Object httpServerEnter(Object req, Object resp, Object target, boolean tomcat) {
        if (isSuppressed() || req == null) {
            return null;
        }
        try {
            Span top = peek();
            if (!tomcat) {
                if ("ERROR".equals(str(Reflect.call(req, "getDispatcherType")))) {
                    return null; // 容器错误页仍属于原始请求。
                }
                if (top != null && top.tomcatRequest != null) {
                    return servletCall(top, false, target);
                }
            }
            if (top != null && !ACTIVE.get().admitChild()) return null;
            String parent = null;
            String traceId = null;
            ServletAccess access = ServletAccess.of(req);
            Object header = access.traceparent(req);
            String[] parsed = parseTraceparent(header == null ? null : header.toString());
            if (parsed != null) {
                traceId = parsed[0];
                parent = parsed[1];
            }
            if (traceId == null) {
                traceId = top != null ? top.traceId : Ids.traceId();
            }
            String method = clip(str(access.method(req), "?"), 64);
            String uri = clip(str(access.uri(req), "?"), 4096);
            Span s = new Span(traceId, Ids.spanId(), parent, Span.Kind.ENTRY,
                    "http-server", method + " " + uri, nowUs());
            s.target = resp;
            if (tomcat) {
                s.tomcatRequest = req;
            }
            s.tag("http.method", method);
            s.tag("http.url", uri);
            access.bind(req, "mini.apm.trace_id", s.traceId);
            access.bind(req, "mini.apm.span_id", s.spanId);
            Object handle = tomcat ? s : servletCall(s, true, target);
            push(s);
            return handle;
        } catch (Throwable t) {
            SimpleLog.debug("httpServerEnter failed: " + t);
            return null;
        }
    }

    private static ServletCall servletCall(Span span, boolean ownsRoot, Object servlet) {
        AgentConfig config = cfg;
        return new ServletCall(span, ownsRoot,
                config != null && config.logCorrelationEnabled() ? MdcScope.enter(servlet, span) : null);
    }

    private record Writing(Span span) {}

    public static Object httpWriteEnter(Object conn) {
        return httpClientEnter(conn, true);
    }

    public static Object httpClientEnter(Object conn) {
        return httpClientEnter(conn, false);
    }

    private static Object httpClientEnter(Object conn, boolean writing) {
        if (isSuppressed() || !(conn instanceof HttpURLConnection http)) {
            return null;
        }
        try {
            Span top = peek();
            if (top == null) {
                return null; // 入口之外不产生孤立出口 span
            }
            if ("http-client".equals(top.component) && top.target == conn) {
                return null; // JDK 在同一连接内重入 getInputStream，不重复建 span
            }
            Trace trace = ACTIVE.get();
            if (trace.lastSkipped != null && trace.lastSkipped.refersTo(http)) return null;
            Span pending = trace.lookup(http);
            if (pending != null) {
                if (writing || pending.target != null || pending.durationMicros != 0) return null;
                // Resume the original EXIT without appending a second node. The
                // caller may have interleaved several writes and SQL calls.
                pending.target = http;
                pending.caller = top;
                trace.current = pending;
                return pending;
            }
            if (!trace.admitChild()) {
                trace.lastSkipped = new WeakReference<>(http);
                return null;
            }
            Object urlObj = http.getURL();
            String url = urlObj == null ? "?" : clip(urlObj.toString(), 4096);
            String method = clip(str(http.getRequestMethod(), "GET"), 64);
            if (writing && http.getDoOutput() && "GET".equals(method)) method = "POST";
            Span s = new Span(top.traceId, Ids.spanId(), top.spanId, Span.Kind.EXIT,
                    "http-client", method + " " + url, nowUs());
            // 下游的直接父节点必须是本次 EXIT，而不是调用方的 ENTRY
            try {
                http.setRequestProperty("traceparent", "00-" + s.traceId + "-" + s.spanId + "-01");
            } catch (IllegalStateException | SecurityException ignored) {
                // Already connected or restricted. Still time the call.
            }
            s.tag("http.method", method);
            s.tag("http.url", url);
            trace.remember(http, s);
            if (writing) {
                trace.spans.add(s);
                return new Writing(s);
            }
            s.target = http;
            push(s);
            return s;
        } catch (Throwable t) {
            SimpleLog.debug("httpClientEnter failed: " + t);
            return null;
        }
    }

    /** Completed acquisitions are siblings of SQL, never part of the SQL duration. */
    public static void hikariBorrow(String pool, long micros, Throwable failure, boolean timeout) {
        AgentConfig config = cfg;
        if (config == null || (failure == null && micros < config.hikariSlowUs())) return;
        Span parent = peek();
        if (parent == null || parent.poolWaits >= 32 || !ACTIVE.get().admitChild()) return;
        long end = nowUs();
        Span wait = new Span(parent.traceId, Ids.spanId(), parent.spanId, Span.Kind.EXIT,
                "hikari", "HikariCP.getConnection", Math.max(parent.startMicros, end - micros));
        wait.durationMicros = micros;
        wait.tag("pool.name", pool);
        wait.tag("pool.timeout", timeout);
        if (failure != null) {
            wait.error = true;
            wait.tag("error.type", failure.getClass().getName());
            wait.tag("error", failure.getClass().getSimpleName());
            wait.tag("error.stack", formatStackTrace(failure, 24, 4096, false));
        }
        parent.poolWaits++;
        ACTIVE.get().spans.add(wait);
    }

    public static Object jdbcEnter(Object stmt) {
        return jdbcEnter(stmt, null);
    }

    public static Object jdbcEnter(Object stmt, String argSql) {
        if (isSuppressed() || stmt == null) {
            return null;
        }
        try {
            Span top = peek();
            if (top == null || !ACTIVE.get().admitChild()) return null;
            // Do not stringify a driver statement: its debug form can include bound values.
            String driver = stmt.getClass().getName();
            String system = driver.startsWith("org.h2.") ? "h2"
                    : driver.startsWith("com.mysql.") ? "mysql"
                    : driver.startsWith("org.postgresql.") ? "postgresql" : "jdbc";
            String sql = argSql;
            if (sql == null && system.equals("h2")) {
                Object template = Reflect.field(Reflect.field(stmt, "command"), "sql");
                if (template instanceof String text) sql = text;
            }
            if (sql == null && system.equals("postgresql")) {
                Object template = Reflect.field(Reflect.field(stmt, "preparedQuery"), "key");
                if (template instanceof String text) sql = text;
            }
            if (sql == null && system.equals("mysql")) {
                Object template = Reflect.field(Reflect.field(stmt, "query"), "originalSql");
                if (template instanceof String text) sql = text;
            }
            if (sql == null) {
                for (String field : new String[]{"originalSql", "sql", "sqlData"}) {
                    if (Reflect.field(stmt, field) instanceof String text) {
                        sql = text;
                        break;
                    }
                }
            }
            if (sql == null || sql.isBlank()) sql = "JDBC";
            if (sql.length() > 256) sql = sql.substring(0, 256) + "...";
            Span s = new Span(top.traceId, Ids.spanId(), top.spanId, Span.Kind.EXIT,
                    "jdbc", sql, nowUs());
            s.tag("db.type", "jdbc");
            s.tag("db.system", system);
            AgentConfig config = cfg;
            if (config != null && config.hasJdbcTargets() && (system.equals("mysql") || system.equals("postgresql"))) {
                // Driver accessors only. Never fetch metadata, cache connections or export the URL.
                Object connection = Reflect.call(stmt, "getConnection");
                if (Reflect.call(connection, "getURL") instanceof String url) {
                    s.tag("mini_apm.db.instance", config.jdbcTarget(url));
                }
            }
            push(s);
            return s;
        } catch (Throwable t) {
            SimpleLog.debug("jdbcEnter failed: " + t);
            return null;
        }
    }

    // ---- 出口 ----

    public static void exit(Object handle, Object result) {
        complete(handle, result, null);
    }

    public static void exitWithError(Object handle, Throwable t) {
        complete(handle, null, t);
    }

    private static void complete(Object handle, Object result, Throwable error) {
        if (handle instanceof Writing write) {
            // getOutputStream returning does not mean the body is sent. In
            // particular, getResponseCode here would send an empty request.
            if (error != null) {
                Span span = write.span();
                span.durationMicros = Math.max(1, nowUs() - span.startMicros);
                recordError(span, error);
            }
            return;
        }
        if (handle instanceof ServletCall call) {
            try {
                if (call.ownsRoot()) {
                    complete(call.root(), result, error);
                } else {
                    recordError(call.root(), error);
                }
            } finally {
                if (call.logScope() != null) {
                    call.logScope().restore();
                }
            }
            return;
        }
        if (!(handle instanceof Span s)) {
            return;
        }
        // getResponseCode may re-enter the instrumented JDK getInputStream.
        suppress(true);
        try {
            finish(s, result, error);
        } finally {
            suppress(false);
        }
    }

    private static void finish(Span s, Object result, Throwable err) {
        s.durationMicros = Math.max(1, nowUs() - s.startMicros);
        Trace finished = pop(s);
        recordError(s, err);
        switch (s.component) {
            case "http-server" -> finishHttpServer(s, err);
            case "http-client" -> {
                HttpURLConnection http = (HttpURLConnection) s.target;
                s.target = null;
                try {
                    int code = http.getResponseCode();
                    s.tag("http.status_code", code);
                    s.error |= code >= 500;
                } catch (Throwable ignored) {
                    // No status available on transport failure.
                }
            }
            case "jdbc" -> {
                if (result instanceof Number n) {
                    s.tag("db.rows", n.longValue());
                }
            }
            default -> {
            }
        }
        if (finished != null) finishTrace(finished);
    }

    private static void finishHttpServer(Span span, Throwable error) {
        Object request = span.tomcatRequest;
        ServletAccess access = request == null ? null : ServletAccess.of(request);
        if (access != null && !span.error && access.error(request) instanceof Throwable cause) {
            recordError(span, cause); // 例如在 Servlet 之前抛出异常的 Filter。
        }
        boolean statusReady = access != null
                ? !Boolean.TRUE.equals(access.async(request))
                : error == null || Boolean.TRUE.equals(Reflect.call(span.target, "isCommitted"));
        // Servlet 回退路径在未提交的响应上看不到容器随后生成的状态，保留未知。
        if (statusReady && Reflect.call(span.target, "getStatus") instanceof Number code) {
            span.tag("http.status_code", code.intValue());
            span.error |= code.intValue() >= 500;
        }
        span.tomcatRequest = null;
        span.target = null;
    }

    private static void recordError(Span span, Throwable error) {
        if (error == null || span.error) {
            return;
        }
        span.error = true;
        boolean includeMessage = cfg == null || cfg.captureExceptionMessages();
        String summary = error.getClass().getSimpleName();
        if (includeMessage && error.getMessage() != null) {
            String message = error.getMessage();
            summary += ": " + message.substring(0, Math.min(message.length(), 1024));
        }
        span.tag("error", summary);
        span.tag("error.type", error.getClass().getName());
        span.tag("error.stack", formatStackTrace(error, 24, 4096, includeMessage));
    }

    /** 异常栈格式化：最多 maxFrames 帧 + 3 层 Caused by，总长度截断到 maxChars。 */
    static String formatStackTrace(Throwable t, int maxFrames, int maxChars, boolean includeMessage) {
        StringBuilder b = new StringBuilder(512);
        try {
            Throwable cur = t;
            int depth = 0;
            while (cur != null && depth < 4 && b.length() < maxChars) {
                if (depth > 0) {
                    b.append("Caused by: ");
                }
                b.append(cur.getClass().getName());
                if (includeMessage && cur.getMessage() != null && b.length() < maxChars) {
                    String message = cur.getMessage();
                    b.append(": ").append(message, 0, Math.min(message.length(), maxChars - b.length()));
                }
                b.append('\n');
                StackTraceElement[] st = cur.getStackTrace();
                int n = Math.min(st.length, maxFrames);
                for (int i = 0; i < n && b.length() < maxChars; i++) {
                    b.append("\tat ").append(st[i]).append('\n');
                }
                if (st.length > n) {
                    b.append("\t... ").append(st.length - n).append(" more\n");
                }
                cur = cur.getCause() == cur ? null : cur.getCause();
                depth++;
            }
        } catch (Throwable ignored) {
            // 格式化失败不影响业务
        }
        if (b.length() > maxChars) {
            b.setLength(maxChars - 3);
            b.append("...");
        }
        return b.toString();
    }

    /** 入口 span 结束：采样决策 + 构建 trace JSON + 入上报队列。 */
    private static void finishTrace(Trace trace) {
        Span root = trace.spans.get(0);
        try {
            AgentConfig c = cfg;
            Exporter e = exporter;
            if (c == null || e == null) {
                return;
            }
            long durMs = root.durationMicros / 1000;
            boolean important = root.error || durMs >= c.slowThresholdMs();
            boolean keep = important || ThreadLocalRandom.current().nextDouble() < c.samplingRate();
            if (!keep) {
                return;
            }
            StringBuilder b = new StringBuilder(1024);
            Json.append(b.append("{\"traceId\":"), root.traceId);
            Json.append(b.append(",\"service\":"), c.service());
            Json.append(b.append(",\"instance\":"), Ids.INSTANCE);
            Json.append(b.append(",\"rootSpanId\":"), root.spanId);
            appendSpan(b.append(",\"spans\":["), root);
            int tagEnd = b.length() - 2;
            // Reserve space for the closing brackets and truncation tags. Count UTF-8
            // incrementally only when the worst case (3 bytes/code unit) could overflow.
            int limit = e.traceByteLimit(important) - 128;
            int measured = 0, bytes = 0;
            for (int i = 1; i < trace.spans.size(); i++) {
                int start = b.length();
                Span child = trace.spans.get(i);
                if (child.durationMicros == 0 && "http-client".equals(child.component)) {
                    child.durationMicros = Math.max(1, root.startMicros + root.durationMicros - child.startMicros);
                    child.tag("mini_apm.incomplete", true);
                }
                appendSpan(b.append(','), child);
                if (b.length() <= limit / 3) continue;
                bytes += Json.utf8Size(b, measured, limit - bytes);
                if (bytes > limit) {
                    b.setLength(start);
                    trace.dropped += trace.spans.size() - i;
                    break;
                }
                measured = b.length();
            }
            if (trace.dropped > 0) {
                b.insert(tagEnd, ",\"mini_apm.spans.dropped\":" + trace.dropped
                        + ",\"mini_apm.spans.limit\":" + trace.limit);
                DROPPED.add(trace.dropped);
                TRUNCATED.increment();
            }
            e.enqueueTrace(b.append("]}").toString(), important);
        } catch (Throwable t) {
            SimpleLog.debug("finishTrace failed: " + t);
        }
    }

    private static void appendSpan(StringBuilder b, Span s) {
        Json.append(b.append("{\"spanId\":"), s.spanId);
        b.append(",\"parentId\":");
        if (s.parentId == null) b.append("null");
        else Json.append(b, s.parentId);
        b.append(",\"kind\":\"").append(s.kind.name()).append('"');
        Json.append(b.append(",\"component\":"), s.component);
        Json.append(b.append(",\"name\":"), s.name);
        b.append(",\"startMicros\":").append(s.startMicros)
                .append(",\"durationMicros\":").append(s.durationMicros)
                .append(",\"error\":").append(s.error)
                .append(",\"tags\":{");
        for (int i = 0; i < s.tagSize; i += 2) {
            if (i > 0) b.append(',');
            Json.append(b, (String) s.tags[i]).append(':');
            Object v = s.tags[i + 1];
            if (v instanceof Number || v instanceof Boolean) b.append(v);
            else Json.append(b, String.valueOf(v));
        }
        b.append("}}");
    }

    private static void push(Span s) {
        Trace trace = ACTIVE.get();
        if (trace == null) {
            trace = new Trace(cfg);
            ACTIVE.set(trace);
        }
        s.caller = trace.current;
        trace.spans.add(s);
        trace.current = s;
    }

    private static Span peek() {
        Trace trace = ACTIVE.get();
        return trace == null ? null : trace.current;
    }

    private static Trace pop(Span s) {
        Trace trace = ACTIVE.get();
        if (trace == null) return null;
        if (trace.current == s) {
            trace.current = s.caller;
        } else {
            for (Span child = trace.current; child != null; child = child.caller) {
                if (child.caller == s) {
                    child.caller = s.caller;
                    break;
                }
            }
        }
        s.caller = null;
        if (trace.current != null) return null;
        ACTIVE.remove();
        return trace;
    }

    private static String clip(String s, int max) {
        return s.length() > max ? s.substring(0, max) : s;
    }

    private static String[] parseTraceparent(String h) {
        if (h == null) {
            return null;
        }
        String[] p = h.split("-");
        if (p.length == 4 && p[1].length() == 32 && p[2].length() == 16) {
            return new String[]{p[1], p[2]};
        }
        return null;
    }

    private static String str(Object o) {
        return o == null ? null : String.valueOf(o);
    }

    private static String str(Object o, String def) {
        String s = str(o);
        return s == null || s.isEmpty() ? def : s;
    }

    private static long nowUs() {
        return EPOCH_US_AT_START + System.nanoTime() / 1000L;
    }

    private static long epochOffsetMicros() {
        Instant.now(); // 初始化时钟实现后再取样，避免把类加载耗时计入偏移。
        long before = System.nanoTime();
        Instant wall = Instant.now();
        long after = System.nanoTime();
        long epochMicros = wall.getEpochSecond() * 1_000_000L + wall.getNano() / 1000L;
        return epochMicros - (before + (after - before) / 2) / 1000L;
    }
}
