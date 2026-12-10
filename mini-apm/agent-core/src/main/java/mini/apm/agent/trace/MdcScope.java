package mini.apm.agent.trace;

import java.lang.reflect.Method;
import java.util.Optional;

/** Temporarily binds agent IDs in the application's SLF4J MDC without a dependency in the agent loader. */
record MdcScope(MdcScope.Methods methods, String previousTrace, String previousSpan) {
    private static final String TRACE = "mini.apm.trace_id";
    private static final String SPAN = "mini.apm.span_id";

    record Methods(Method get, Method put, Method remove) {}

    private static final ClassValue<Optional<Methods>> MDC = new ClassValue<>() {
        @Override
        protected Optional<Methods> computeValue(Class<?> servlet) {
            try {
                Class<?> mdc = Class.forName("org.slf4j.MDC", false, servlet.getClassLoader());
                return Optional.of(new Methods(
                        mdc.getMethod("get", String.class),
                        mdc.getMethod("put", String.class, String.class),
                        mdc.getMethod("remove", String.class)));
            } catch (ReflectiveOperationException | RuntimeException | LinkageError ignored) {
                return Optional.empty();
            }
        }
    };

    static MdcScope enter(Object servlet, Span span) {
        if (servlet == null) {
            return null;
        }
        Methods methods = MDC.get(servlet.getClass()).orElse(null);
        if (methods == null) {
            return null;
        }
        MdcScope scope = null;
        try {
            scope = new MdcScope(methods,
                    (String) methods.get().invoke(null, TRACE),
                    (String) methods.get().invoke(null, SPAN));
            methods.put().invoke(null, TRACE, span.traceId);
            methods.put().invoke(null, SPAN, span.spanId);
            return scope;
        } catch (ReflectiveOperationException | RuntimeException | LinkageError ignored) {
            if (scope != null) {
                scope.restore();
            }
            return null;
        }
    }

    void restore() {
        restore(TRACE, previousTrace);
        restore(SPAN, previousSpan);
    }

    private void restore(String key, String oldValue) {
        try {
            if (oldValue == null) {
                methods.remove().invoke(null, key);
            } else {
                methods.put().invoke(null, key, oldValue);
            }
        } catch (ReflectiveOperationException | RuntimeException | LinkageError ignored) {
            // Application logging must remain independent of the agent.
        }
    }
}
