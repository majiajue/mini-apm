package mini.apm.agent.util;

import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.Optional;
import java.util.concurrent.ConcurrentHashMap;

/** Scope accessible members and misses to the actual class, including its defining loader. */
public final class Reflect {

    private static final Object[] NO_ARGS = new Object[0];

    private static final class Members {
        // Probe calls have 0–2 arguments. Avoid building a composite key on every getter.
        final ConcurrentHashMap<String, Optional<Method>> getters = new ConcurrentHashMap<>();
        final ConcurrentHashMap<String, Optional<Method>> oneArg = new ConcurrentHashMap<>();
        final ConcurrentHashMap<String, Optional<Method>> twoArgs = new ConcurrentHashMap<>();
        final ConcurrentHashMap<String, Optional<Field>> fields = new ConcurrentHashMap<>();
    }

    // A global map of Method/Field values would keep application loaders alive after redeployment.
    private static final ClassValue<Members> CACHE = new ClassValue<>() {
        @Override
        protected Members computeValue(Class<?> type) {
            return new Members();
        }
    };

    private Reflect() {
    }

    public static Object call(Object target, String method) {
        return call(target, method, NO_ARGS);
    }

    public static Object call(Object target, String method, Object... args) {
        if (target == null) return null;
        try {
            Class<?> type = target.getClass();
            int arity = args == null ? 0 : args.length;
            Members members = CACHE.get(type);
            var methods = switch (arity) {
                case 0 -> members.getters;
                case 1 -> members.oneArg;
                case 2 -> members.twoArgs;
                default -> null;
            };
            Optional<Method> cached = methods == null ? findMethod(type, method, arity) : methods.get(method);
            if (cached == null) cached = methods.computeIfAbsent(method, k -> findMethod(type, k, arity));
            return cached.isPresent() ? cached.get().invoke(target, args) : null;
        } catch (Throwable ignored) {
            return null;
        }
    }

    public static Object field(Object target, String name) {
        if (target == null) return null;
        try {
            Class<?> type = target.getClass();
            var fields = CACHE.get(type).fields;
            Optional<Field> cached = fields.get(name);
            if (cached == null) cached = fields.computeIfAbsent(name, k -> findField(type, k));
            return cached.isPresent() ? cached.get().get(target) : null;
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static Optional<Field> findField(Class<?> type, String name) {
        for (Class<?> c = type; c != null; c = c.getSuperclass()) {
            try {
                Field field = c.getDeclaredField(name);
                return field.trySetAccessible() ? Optional.of(field) : Optional.empty();
            } catch (NoSuchFieldException ignored) {
                // Continue with the parent class.
            }
        }
        return Optional.empty();
    }

    private static Optional<Method> findMethod(Class<?> type, String name, int arity) {
        // JPMS may hide the concrete class but expose a superclass declaration
        // (e.g. sun.net.www.protocol.http vs java.net.HttpURLConnection).
        for (Class<?> c = type; c != null; c = c.getSuperclass()) {
            for (Method method : c.getDeclaredMethods()) {
                if (method.getName().equals(name) && method.getParameterCount() == arity
                        && method.trySetAccessible()) return Optional.of(method);
            }
        }
        return Optional.empty();
    }
}
