package mini.apm.agent.selftest;

import mini.apm.agent.instrument.Pointcut;
import mini.apm.agent.instrument.Weaver;
import mini.apm.bridge.Bridge;

import java.io.InputStream;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/**
 * 织入器自测（不依赖 JUnit，main 直接跑）：
 * 对合成类做与生产相同的 transform，加载并调用，断言行为不变、埋点被触发。
 * 覆盖全部返回类型（void/ref/int/boolean/long/float/double）与异常路径。
 */
public final class SelfTest {

    // ---- 计数桥 ----
    static final Map<String, Integer> COUNT = new ConcurrentHashMap<>();
    static volatile Object lastResult;
    static volatile Object lastError;

    static final class CountingBridge implements Bridge.Impl {
        private static void bump(String k) {
            COUNT.merge(k, 1, Integer::sum);
        }

        public Object enter(String type, Object target, Object[] args) {
            bump("enter");
            bump("enter:" + type);
            return "handle";
        }

        public void exit(Object span, Object result) {
            bump("exit");
            lastResult = result;
        }

        public void exitWithError(Object span, Throwable t) {
            bump("exitErr");
            lastError = t;
        }
    }

    // ---- 合成目标：内部名 mini/apm/agent/selftest/SelfTest$Target ----
    public static class Target {
        public String ping(int v) {
            return "pong" + v;
        }

        public long mul(long a, long b) {
            return a * b;
        }

        public double div(int a, int b) {
            return (double) a / b;
        }

        public boolean flag(boolean v) {
            return !v;
        }

        public void log(String msg) {
            // void + 引用参数
        }

        public float half(float v) {
            return v / 2f;
        }

        public String boom() {
            throw new IllegalStateException("boom");
        }
    }

    public static void main(String[] args) throws Exception {
        Bridge.init(new CountingBridge());
        String cn = "mini/apm/agent/selftest/SelfTest$Target";
        List<Pointcut> pcs = List.of(
                Pointcut.of("test", cn, "ping", "(I)Ljava/lang/String;"),
                Pointcut.of("test", cn, "mul", "(JJ)J"),
                Pointcut.of("test", cn, "div", "(II)D"),
                Pointcut.of("test", cn, "flag", "(Z)Z"),
                Pointcut.of("test", cn, "log", "(Ljava/lang/String;)V"),
                Pointcut.of("test", cn, "half", "(F)F"),
                Pointcut.of("test", cn, "boom", "()Ljava/lang/String;"));

        byte[] original = read(cn);
        byte[] woven = Weaver.transform(original, pcs, null, SelfTest.class.getClassLoader());
        check(woven != null, "transform produced bytes");

        String dotted = cn.replace('/', '.');
        ClassLoader cl = new ClassLoader(SelfTest.class.getClassLoader()) {
            private Class<?> wovenClass;

            // 必须子优先：Target 也在 classpath 上，走默认委托会加载到未织入的原始类
            @Override
            protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
                if (name.equals(dotted)) {
                    if (wovenClass == null) {
                        wovenClass = defineClass(name, woven, 0, woven.length);
                    }
                    return wovenClass;
                }
                return super.loadClass(name, resolve);
            }
        };
        Class<?> target = cl.loadClass(dotted);
        Object t = target.getDeclaredConstructor().newInstance();
        var m = new java.util.HashMap<String, java.lang.reflect.Method>();
        for (var mm : target.getMethods()) {
            m.put(mm.getName(), mm);
        }

        int enter0 = COUNT.getOrDefault("enter", 0);

        check("pong7".equals(m.get("ping").invoke(t, 7)), "ping returns original value");
        check(lastResult.equals("pong7"), "exit received ref result");

        check(12L == (Long) m.get("mul").invoke(t, 3L, 4L), "mul long");
        check(lastResult.equals(12L), "exit received boxed long");
        check(2.5 == (Double) m.get("div").invoke(t, 5, 2), "div double");
        check(Boolean.TRUE.equals(m.get("flag").invoke(t, false)), "flag boolean");
        check(21f == (Float) m.get("half").invoke(t, 42f), "half float");
        m.get("log").invoke(t, "x");
        check(lastResult == null, "void result is null");

        boolean threw = false;
        try {
            m.get("boom").invoke(t);
        } catch (java.lang.reflect.InvocationTargetException e) {
            threw = e.getCause() instanceof IllegalStateException && "boom".equals(e.getCause().getMessage());
        }
        check(threw, "boom rethrows original exception");
        check(lastError instanceof IllegalStateException, "exitWithError got throwable");

        int enters = COUNT.getOrDefault("enter", 0) - enter0;
        check(enters == 7, "enter called for all 7 pointcuts (got " + enters + ")");
        check(COUNT.getOrDefault("exit", 0) == 6, "6 normal exits");
        check(COUNT.getOrDefault("exitErr", 0) == 1, "1 error exit");

        System.out.println("SELFTEST PASS");
    }

    private static byte[] read(String internalName) throws Exception {
        try (InputStream in = SelfTest.class.getResourceAsStream(
                internalName.substring(internalName.lastIndexOf('/') + 1) + ".class")) {
            if (in == null) {
                throw new IllegalStateException("resource not found for " + internalName);
            }
            return in.readAllBytes();
        }
    }

    private static void check(boolean ok, String what) {
        System.out.println((ok ? "  ok   " : "  FAIL ") + what);
        if (!ok) {
            throw new IllegalStateException("selftest failed: " + what);
        }
    }
}
