package mini.apm.agent.trace;

import mini.apm.agent.AgentConfig;
import mini.apm.agent.Exporter;
import mini.apm.agent.SimpleLog;
import mini.apm.agent.util.Ids;
import mini.apm.agent.util.Json;
import mini.apm.agent.util.Reflect;

import java.time.Instant;
import java.util.ArrayDeque;
import java.util.Iterator;
import java.util.concurrent.ThreadLocalRandom;

/**
 * 调用上下文（设计文档 5.4）：线程 span 栈 + 入口采样 + trace JSON 构建。
 * 只处理同步调用；跨线程传播在 M5 之后再考虑。
 */
public final class Tracer {

    private static final ThreadLocal<ArrayDeque<Span>> STACK = ThreadLocal.withInitial(ArrayDeque::new);
    private static final ThreadLocal<Boolean> SUPPRESS = ThreadLocal.withInitial(() -> Boolean.FALSE);
    private static final String SERVLET_ERROR = "jakarta.servlet.error.exception";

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
            String parent = null;
            String traceId = null;
            Object header = Reflect.call(req, "getHeader", "traceparent");
            String[] parsed = parseTraceparent(header == null ? null : header.toString());
            if (parsed != null) {
                traceId = parsed[0];
                parent = parsed[1];
            }
            if (traceId == null) {
                traceId = top != null ? top.traceId : Ids.traceId();
            }
            String method = str(Reflect.call(req, "getMethod"), "?");
            String uri = str(Reflect.call(req, "getRequestURI"), "?");
            Span s = new Span(traceId, Ids.spanId(), parent, Span.Kind.ENTRY,
                    "http-server", method + " " + uri, nowUs());
            s.target = resp;
            if (tomcat) {
                s.tomcatRequest = req;
            }
            s.tag("http.method", method);
            s.tag("http.url", uri);
            Reflect.call(req, "setAttribute", "mini.apm.trace_id", s.traceId);
            Reflect.call(req, "setAttribute", "mini.apm.span_id", s.spanId);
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

    public static Object httpClientEnter(Object conn) {
        if (isSuppressed() || conn == null) {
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
            Object urlObj = Reflect.call(conn, "getURL");
            String url = urlObj == null ? "?" : urlObj.toString();
            String method = str(Reflect.call(conn, "getRequestMethod"), "GET");
            Span s = new Span(top.traceId, Ids.spanId(), top.spanId, Span.Kind.EXIT,
                    "http-client", method + " " + url, nowUs());
            s.target = conn;
            // 下游的直接父节点必须是本次 EXIT，而不是调用方的 ENTRY
            Reflect.call(conn, "setRequestProperty", "traceparent",
                    "00-" + s.traceId + "-" + s.spanId + "-01");
            s.tag("http.method", method);
            s.tag("http.url", url);
            s.tag("http.status_code", 0);
            push(s);
            return s;
        } catch (Throwable t) {
            SimpleLog.debug("httpClientEnter failed: " + t);
            return null;
        }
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
            if (top == null) {
                return null;
            }
            String sql = argSql;
            if (sql == null) {
                sql = str(Reflect.field(stmt, "sqlData"));
            }
            if (sql == null) {
                sql = str(Reflect.field(stmt, "sql"));
            }
            if (sql == null) {
                sql = str(Reflect.field(stmt, "originalSql"));
            }
            if (sql == null) {
                sql = str(Reflect.call(stmt, "toString"), "unknown");
            }
            if (sql.length() > 256) {
                sql = sql.substring(0, 256) + "...";
            }
            Object connObj = Reflect.call(stmt, "getConnection");
            String url = str(Reflect.call(connObj, "getURL"), "");
            Span s = new Span(top.traceId, Ids.spanId(), top.spanId, Span.Kind.EXIT,
                    "jdbc", sql.replaceAll("\\s+", " "), nowUs());
            s.tag("db.type", "jdbc");
            if (!url.isEmpty()) {
                s.tag("db.url", url);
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
        pop(s);
        recordError(s, err);
        switch (s.component) {
            case "http-server" -> finishHttpServer(s, err);
            case "http-client" -> {
                Object code = Reflect.call(s.target, "getResponseCode");
                if (code instanceof Number n) {
                    s.tags.put("http.status_code", n.intValue());
                    if (n.intValue() >= 500) {
                        s.error = true;
                    }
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
        Span parent = peek();
        if (s.kind == Span.Kind.ENTRY && parent == null) {
            finishTrace(s);
        } else if (parent != null) {
            parent.children.add(s);
        } else {
            finishTrace(s); // 兜底：无父的 EXIT 也独立成 trace
        }
    }

    private static void finishHttpServer(Span span, Throwable error) {
        Object request = span.tomcatRequest;
        if (request != null && !span.error && Reflect.call(request, "getAttribute", SERVLET_ERROR) instanceof Throwable cause) {
            recordError(span, cause); // 例如在 Servlet 之前抛出异常的 Filter。
        }
        boolean statusReady = request != null
                ? !Boolean.TRUE.equals(Reflect.call(request, "isAsync"))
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
    private static void finishTrace(Span root) {
        try {
            AgentConfig c = cfg;
            Exporter e = exporter;
            if (c == null || e == null) {
                return;
            }
            long durMs = root.durationMicros / 1000;
            boolean keep = root.error
                    || durMs >= c.slowThresholdMs()
                    || ThreadLocalRandom.current().nextDouble() < c.samplingRate();
            if (!keep) {
                return;
            }
            StringBuilder b = new StringBuilder(1024);
            b.append("{\"traceId\":").append(Json.str(root.traceId))
                    .append(",\"service\":").append(Json.str(c.service()))
                    .append(",\"instance\":").append(Json.str(Ids.INSTANCE))
                    .append(",\"rootSpanId\":").append(Json.str(root.spanId))
                    .append(",\"spans\":[");
            appendSpan(b, root, true);
            b.append("]}");
            e.enqueueTrace(b.toString());
        } catch (Throwable t) {
            SimpleLog.debug("finishTrace failed: " + t);
        }
    }

    private static void appendSpan(StringBuilder b, Span s, boolean first) {
        if (!first) {
            b.append(',');
        }
        b.append("{\"spanId\":").append(Json.str(s.spanId))
                .append(",\"parentId\":").append(s.parentId == null ? "null" : Json.str(s.parentId))
                .append(",\"kind\":\"").append(s.kind.name()).append("\",")
                .append("\"component\":").append(Json.str(s.component))
                .append(",\"name\":").append(Json.str(s.name))
                .append(",\"startMicros\":").append(s.startMicros)
                .append(",\"durationMicros\":").append(s.durationMicros)
                .append(",\"error\":").append(s.error)
                .append(",\"tags\":{");
        boolean f2 = true;
        for (java.util.Map.Entry<String, Object> en : s.tags.entrySet()) {
            if (!f2) {
                b.append(',');
            }
            b.append(Json.str(en.getKey())).append(':').append(tagValue(en.getValue()));
            f2 = false;
        }
        b.append("}}");
        for (Span child : s.children) {
            appendSpan(b, child, false);
        }
    }

    private static String tagValue(Object v) {
        if (v instanceof Number || v instanceof Boolean) {
            return String.valueOf(v);
        }
        return Json.str(String.valueOf(v));
    }

    // ---- 栈操作 ----

    private static void push(Span s) {
        STACK.get().push(s);
    }

    private static Span peek() {
        ArrayDeque<Span> st = STACK.get();
        return st.isEmpty() ? null : st.peek();
    }

    private static void pop(Span s) {
        ArrayDeque<Span> st = STACK.get();
        if (!st.isEmpty() && st.peek() == s) {
            st.pop();
            if (st.isEmpty()) {
                STACK.remove(); // 避免线程复用后的泄漏
            }
            return;
        }
        // 顺序异常时容错移除
        Iterator<Span> it = st.descendingIterator();
        while (it.hasNext()) {
            if (it.next() == s) {
                it.remove();
                break;
            }
        }
    }

    // ---- 工具 ----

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
