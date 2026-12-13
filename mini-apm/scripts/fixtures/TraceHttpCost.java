package mini.apm.agent;

import com.sun.management.ThreadMXBean;
import mini.apm.agent.trace.Span;
import mini.apm.agent.trace.Tracer;

import java.lang.management.ManagementFactory;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.file.Files;
import java.util.Arrays;

/** Isolate synchronous probe work from networking, the collector and the load generator. */
public final class TraceHttpCost {
    private static final ThreadMXBean BEAN = (ThreadMXBean) ManagementFactory.getThreadMXBean();
    private static final long THREAD = Thread.currentThread().getId();
    private static final Object STATEMENT = new Object();
    private String trace, span;

    public String getMethod() { return "GET"; }
    public String getRequestURI() { return "/api/orders/1"; }
    public String getHeader(String key) { return null; }
    public Object getAttribute(String key) { return null; }
    public boolean isAsync() { return false; }
    public int getStatus() { return 200; }
    public void setAttribute(String key, Object value) {
        if (key.equals("mini.apm.trace_id")) trace = (String) value;
        if (key.equals("mini.apm.span_id")) span = (String) value;
    }
    private static final class Connection extends HttpURLConnection {
        String header;
        Connection() throws Exception { super(new URL("http://127.0.0.1:8082/api/stock/1")); }
        public void connect() { throw new AssertionError("no network"); }
        public void disconnect() {}
        public boolean usingProxy() { return false; }
        public int getResponseCode() { return 200; }
        public void setRequestProperty(String key, String value) {
            if (key.equals("traceparent")) header = value;
        }
    }

    private void request(Connection conn) {
        trace = span = conn.header = null;
        Span root = (Span) Tracer.httpServerEnter(this, this, null, true);
        Object servlet = Tracer.httpServerEnter(this, this, this, false);
        Object sql = Tracer.jdbcEnter(STATEMENT, "select * from orders where id = ?");
        Tracer.exit(sql, null);
        Span exit = (Span) Tracer.httpClientEnter(conn);
        if (root == null || servlet == null || sql == null || exit == null || Tracer.httpClientEnter(conn) != null
                || !root.traceId.equals(trace) || !root.spanId.equals(span) || !span.equals(exit.parentId)
                || conn.header == null || !conn.header.regionMatches(3, trace, 0, 32)
                || !conn.header.regionMatches(36, exit.spanId, 0, 16)) throw new AssertionError("broken link");
        Tracer.exit(exit, null);
        Tracer.exit(servlet, null);
        Tracer.exit(root, null);
        if (root.error || exit.error || Tracer.httpClientEnter(conn) != null) throw new AssertionError("bad exit");
    }

    public static void main(String[] args) throws Exception {
        if (!BEAN.isCurrentThreadCpuTimeSupported() || !BEAN.isThreadAllocatedMemorySupported()) {
            throw new UnsupportedOperationException("requires thread CPU time and allocation counters");
        }
        BEAN.setThreadCpuTimeEnabled(true);
        BEAN.setThreadAllocatedMemoryEnabled(true);
        var dir = Files.createTempDirectory("http-cost");
        var file = dir.resolve("agent.conf");
        try {
            Files.writeString(file, "sampling.rate=0\nslow.threshold.ms=60000\n");
            AgentConfig cfg = AgentConfig.load(dir, "orders");
            Exporter exporter = new Exporter(cfg);
            Tracer.init(cfg, exporter);
            TraceHttpCost app = new TraceHttpCost();
            Connection conn = new Connection();
            int count = 100000;
            long[] cpu = new long[7], allocations = new long[7];
            for (int i = 0; i < 2 * count; i++) app.request(conn);
            for (int j = 0; j < cpu.length; j++) {
                long bytes = BEAN.getThreadAllocatedBytes(THREAD);
                long start = BEAN.getCurrentThreadCpuTime();
                for (int i = 0; i < count; i++) app.request(conn);
                cpu[j] = (BEAN.getCurrentThreadCpuTime() - start) / count;
                allocations[j] = (BEAN.getThreadAllocatedBytes(THREAD) - bytes) / count;
            }
            Arrays.sort(cpu);
            Arrays.sort(allocations);
            if (exporter.stats().pending() != 0) throw new AssertionError("unexpected export");
            System.out.printf("PASS ns/request=%d bytes/request=%d%n", cpu[3], allocations[3]);
        } finally {
            Files.deleteIfExists(file);
            Files.delete(dir);
        }
    }
}
