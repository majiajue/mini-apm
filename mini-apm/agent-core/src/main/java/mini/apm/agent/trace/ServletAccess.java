package mini.apm.agent.trace;

import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.reflect.Method;

/** Resolve the hot servlet request methods once per concrete class, without linking a servlet API. */
final class ServletAccess {
    private static final ClassValue<ServletAccess> REQUESTS = new ClassValue<>() {
        protected ServletAccess computeValue(Class<?> type) { return new ServletAccess(type); }
    };

    static ServletAccess of(Object request) { return REQUESTS.get(request.getClass()); }

    private final MethodHandle method, uri, header, attribute, setAttribute, async;

    private ServletAccess(Class<?> type) {
        method = resolve(type, "getMethod");
        uri = resolve(type, "getRequestURI");
        header = resolve(type, "getHeader", String.class);
        attribute = resolve(type, "getAttribute", String.class);
        async = resolve(type, "isAsync");
        MethodHandle setter = resolve(type, "setAttribute", String.class, Object.class);
        setAttribute = setter != null ? setter : resolve(type, "setAttribute", String.class, String.class);
    }

    private static MethodHandle resolve(Class<?> type, String name, Class<?>... args) {
        // Keep the original virtual dispatch even on non-public request wrappers.
        for (Class<?> c = type; c != null; c = c.getSuperclass()) {
            try {
                Method method = c.getMethod(name, args);
                if (method.trySetAccessible()) {
                    return MethodHandles.lookup().unreflect(method)
                            .asType(MethodType.genericMethodType(args.length + 1));
                }
            } catch (ReflectiveOperationException | RuntimeException | LinkageError ignored) {
                // Missing optional method or inaccessible implementation.
            }
        }
        return null;
    }

    Object method(Object request) { return read(method, request); }
    Object uri(Object request) { return read(uri, request); }
    Object async(Object request) { return read(async, request); }

    private static Object read(MethodHandle getter, Object request) {
        if (getter == null) return null;
        try { return getter.invokeExact(request); }
        catch (Throwable ignored) { return null; }
    }

    Object traceparent(Object request) {
        if (header == null) return null;
        try { return header.invokeExact(request, (Object) "traceparent"); }
        catch (Throwable ignored) { return null; }
    }

    Object error(Object request) {
        if (attribute == null) return null;
        try { return attribute.invokeExact(request, (Object) "jakarta.servlet.error.exception"); }
        catch (Throwable ignored) { return null; }
    }

    void bind(Object request, String key, String value) {
        if (setAttribute == null) return;
        try {
            Object ignored = setAttribute.invokeExact(request, (Object) key, (Object) value);
        } catch (Throwable ignored) {
            // Logging correlation is optional. Preserve the trace if the wrapper rejects attributes.
        }
    }
}
