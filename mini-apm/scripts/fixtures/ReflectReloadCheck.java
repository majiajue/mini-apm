import mini.apm.agent.trace.Span;
import mini.apm.agent.trace.Tracer;
import mini.apm.agent.util.Reflect;

import java.lang.ref.WeakReference;
import java.net.URL;
import java.net.URLClassLoader;
import java.util.ArrayList;
import java.util.List;

/** Compile into a temporary classes directory, then run with class unloading and explicit GC enabled. */
public class ReflectReloadCheck {
    public static class Target {
        private final String value;

        public Target(String value) {
            this.value = value;
        }

        private String bound;
        public String getMethod() { return "GET"; }
        public String getRequestURI() { return "/" + value; }
        public String getHeader(String key) { return "00-" + "1".repeat(32) + "-" + "2".repeat(16) + "-01"; }
        public boolean isAsync() { return false; }
        public int getStatus() { return 500; }
        public Object getAttribute(String key) { throw new UnsupportedOperationException(); }
        public void setAttribute(String key, Object value) {
            if ("mini.apm.trace_id".equals(key)) throw new UnsupportedOperationException();
            bound = (String) value;
        }

        public String read() {
            return value;
        }
    }

    static boolean load(int n, List<WeakReference<ClassLoader>> references) throws Exception {
        URL folder = ReflectReloadCheck.class.getProtectionDomain().getCodeSource().getLocation();
        try (URLClassLoader loader = new URLClassLoader(new URL[]{folder}, null)) {
            references.add(new WeakReference<>(loader));
            String value = "app-" + n;
            Object target = loader.loadClass("ReflectReloadCheck$Target").getConstructor(String.class).newInstance(value);
            Object method = Reflect.call(target, "read");
            Object field = Reflect.field(target, "value");
            Span entry = (Span) Tracer.httpServerEnter(target, target, null, true);
            Tracer.exit(entry, null);
            return entry != null && entry.error && entry.name.equals("GET /" + value)
                    && "1".repeat(32).equals(entry.traceId) && "2".repeat(16).equals(entry.parentId)
                    && entry.spanId.equals(Reflect.field(target, "bound"))
                    && value.equals(method) && value.equals(field)
                    && Reflect.field(target, "missing") == null && Reflect.call(target, "missing") == null;
        }
    }

    public static void main(String[] args) throws Exception {
        var references = new ArrayList<WeakReference<ClassLoader>>();
        int matches = 0;
        for (int n = 0; n < 64; n++) if (load(n, references)) matches++;
        for (int i = 0; i < 20 && references.stream().anyMatch(r -> r.get() != null); i++) {
            System.gc();
            Thread.sleep(50);
        }
        long retained = references.stream().filter(r -> r.get() != null).count();
        System.out.println("matched=" + matches + " of 64, retained loaders=" + retained);
        if (matches != 64 || retained != 0) throw new AssertionError("cache isolation or unloading failed");
    }
}
