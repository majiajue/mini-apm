package mini.apm.agent;

import mini.apm.agent.trace.Tracer;

import java.lang.ref.WeakReference;
import java.lang.reflect.Field;
import java.sql.SQLTimeoutException;
import java.sql.SQLTransientConnectionException;
import java.util.Arrays;
import java.util.regex.Pattern;

/** No Hikari dependency, JMX registration, or strong references to application classes. */
final class HikariPools {
    private static final int LIMIT = 16;
    private static final Pattern NAME = Pattern.compile("[A-Za-z0-9][A-Za-z0-9_.-]{0,63}");
    private static volatile Pool[] pools = new Pool[0];
    private static int sequence;

    private HikariPools() {}

    static Borrow enter(Object target) {
        if (target == null) return null;
        Pool[] current = pools;
        for (Pool pool : current) {
            if (pool.get() == target) return new Borrow(pool, System.nanoTime());
        }
        if (current.length >= LIMIT) return null;
        Pool pool = register(target);
        return pool == null ? null : new Borrow(pool, System.nanoTime());
    }

    // HikariPool inherits the public config field from package-private PoolBase.
    private static Object configuration(Object target) throws ReflectiveOperationException {
        Field field = target.getClass().getField("config");
        if (!field.canAccess(target)) field.trySetAccessible();
        return field.get(target);
    }

    private static int number(Object target, String method) throws ReflectiveOperationException {
        return ((Number) target.getClass().getMethod(method).invoke(target)).intValue();
    }

    private static synchronized Pool register(Object target) {
        for (Pool pool : pools) {
            if (pool.get() == target) return pool;
        }
        if (pools.length >= LIMIT) return null;
        String name = "";
        try {
            Object config = configuration(target);
            Object raw = config.getClass().getMethod("getPoolName").invoke(config);
            if (raw instanceof String value && NAME.matcher(value).matches()) name = value;
        } catch (ReflectiveOperationException | RuntimeException ignored) {
            // Only a short logical pool name can leave the JVM.
        }
        while (name.isEmpty() || inUse(name)) name = "pool-" + (++sequence);
        Pool pool = new Pool(target, name);
        Pool[] next = Arrays.copyOf(pools, pools.length + 1);
        next[next.length - 1] = pool;
        pools = next;
        return pool;
    }

    private static boolean inUse(String name) {
        for (Pool pool : pools) if (pool.name.equals(name)) return true;
        return false;
    }

    static void snapshot(StringBuilder output) {
        for (Pool pool : pools) {
            Object target = pool.get();
            if (target == null || closed(target)) {
                remove(pool);
                continue;
            }
            int mark = output.length();
            try {
                pool.sample(output, target);
            } catch (Throwable ignored) {
                // A driver version mismatch must never break the JVM metric batch.
                output.setLength(mark);
            }
        }
    }

    private static boolean closed(Object target) {
        try {
            Class<?> type = target.getClass();
            return type.getField("poolState").getInt(target) == type.getField("POOL_SHUTDOWN").getInt(null);
        } catch (ReflectiveOperationException | RuntimeException ignored) {
            return false;
        }
    }

    private static synchronized void remove(Pool gone) {
        pools = Arrays.stream(pools).filter(p -> p != gone).toArray(Pool[]::new);
    }

    record Borrow(Pool pool, long start) {
        void finish(Throwable failure) {
            long micros = Math.max(1, (System.nanoTime() - start) / 1000);
            boolean timeout = failure instanceof SQLTransientConnectionException || failure instanceof SQLTimeoutException;
            pool.record(micros, failure != null, timeout);
            Tracer.hikariBorrow(pool.name, micros, failure, timeout);
        }
    }

    private static final class Pool extends WeakReference<Object> {
        final String name;
        private static final int CALLS = 0, ERRORS = 1, TIMEOUTS = 2, MAX_US = 3;
        // Separate busy writers by at least 128 bytes without retaining thread-local state.
        private final long[][] slots = new long[32][16];

        Pool(Object target, String name) {
            super(target);
            this.name = name;
        }

        void record(long micros, boolean failed, boolean timeout) {
            long[] slot = slots[(int) Thread.currentThread().getId() & (slots.length - 1)];
            synchronized (slot) {
                slot[CALLS]++;
                if (failed) slot[ERRORS]++;
                if (timeout) slot[TIMEOUTS]++;
                slot[MAX_US] = Math.max(slot[MAX_US], micros);
            }
        }

        private void gauge(StringBuilder out, String metric, long value) {
            MetricsCollector.metric(out, false, "hikari." + metric, value, "pool", name);
        }

        void sample(StringBuilder out, Object target) throws ReflectiveOperationException {
            gauge(out, "connections.active", number(target, "getActiveConnections"));
            gauge(out, "connections.idle", number(target, "getIdleConnections"));
            gauge(out, "connections.total", number(target, "getTotalConnections"));
            gauge(out, "connections.pending", number(target, "getThreadsAwaitingConnection"));
            gauge(out, "connections.max", number(configuration(target), "getMaximumPoolSize"));
            long completed = 0, failed = 0, timedOut = 0, peak = 0;
            for (long[] slot : slots) {
                synchronized (slot) {
                    completed += slot[CALLS];
                    failed += slot[ERRORS];
                    timedOut += slot[TIMEOUTS];
                    peak = Math.max(peak, slot[MAX_US]);
                    slot[CALLS] = slot[ERRORS] = slot[TIMEOUTS] = slot[MAX_US] = 0;
                }
            }
            gauge(out, "acquire.calls", completed);
            gauge(out, "acquire.errors", failed);
            gauge(out, "acquire.timeouts", timedOut);
            if (completed > 0) gauge(out, "acquire.max_us", peak);
        }
    }
}
