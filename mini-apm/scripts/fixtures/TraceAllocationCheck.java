package mini.apm.agent;

import com.sun.management.ThreadMXBean;
import mini.apm.agent.trace.Span;
import mini.apm.agent.trace.Tracer;

import java.lang.management.ManagementFactory;
import java.nio.file.Files;
import java.nio.file.Path;

/** Measure allocations on one application thread. No network, ASM, exporter worker or sampled payloads. */
public class TraceAllocationCheck {
    private static final TraceAllocationCheck HTTP = new TraceAllocationCheck();
    private static final Object STATEMENT = new Object();
    private static final ThreadMXBean BEAN = (ThreadMXBean) ManagementFactory.getThreadMXBean();
    private static final long THREAD = Thread.currentThread().getId();

    public String getMethod() { return "GET"; }
    public String getRequestURI() { return "/test"; }
    public String getHeader(String name) { return null; }
    public Object getAttribute(String name) { return null; }
    public void setAttribute(String name, String value) {}
    public int getStatus() { return 200; }
    public boolean isAsync() { return false; }

    private static int request(int calls) {
        Span root = (Span) Tracer.httpServerEnter(HTTP, HTTP, null, true);
        if (root == null) throw new AssertionError("missing root");
        int kept = 0;
        for (int i = 0; i < calls; i++) {
            Object span = Tracer.jdbcEnter(STATEMENT, "SELECT 1");
            if (span != null) kept++;
            Tracer.exit(span, null);
        }
        Tracer.exit(root, null);
        return kept;
    }

    private static void measure(int calls, int repeats, int expected) {
        long start = BEAN.getThreadAllocatedBytes(THREAD);
        for (int i = 0; i < repeats; i++) {
            if (request(calls) != expected) throw new AssertionError("unexpected JDBC count");
        }
        long bytes = BEAN.getThreadAllocatedBytes(THREAD) - start;
        System.out.printf("%d JDBC calls, %d recorded, %d bytes/request%n", calls, expected, bytes / repeats);
    }

    public static void main(String[] args) throws Exception {
        if (!BEAN.isThreadAllocatedMemorySupported()) throw new UnsupportedOperationException("thread allocations");
        BEAN.setThreadAllocatedMemoryEnabled(true);
        Path tmp = Files.createTempDirectory("trace-alloc");
        Path conf = tmp.resolve("agent.conf");
        try {
            Files.writeString(conf, "sampling.rate=0\nslow.threshold.ms=60000\n");
            AgentConfig cfg = AgentConfig.load(tmp, "test");
            Exporter exporter = new Exporter(cfg);
            Tracer.init(cfg, exporter);
            for (int i = 0; i < 30000; i++) request(1);
            for (int i = 0; i < 10; i++) request(10000);
            measure(1, 50000, 1);
            measure(10000, 50, args.length > 0 && args[0].equals("--baseline") ? 10000 : 255);
            if (exporter.stats().pending() != 0) throw new AssertionError("unexpected sample");
        } finally {
            Files.deleteIfExists(conf);
            Files.delete(tmp);
        }
    }
}
