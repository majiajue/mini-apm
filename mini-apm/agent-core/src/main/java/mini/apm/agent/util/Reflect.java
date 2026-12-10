package mini.apm.agent.util;

import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/** 反射工具：方法查找带缓存；任何失败返回 null（探针绝不能因反射拖垮宿主）。 */
public final class Reflect {

    private static final Map<String, Method> METHODS = new ConcurrentHashMap<>();
    private static final Map<String, Boolean> METHOD_MISS = new ConcurrentHashMap<>();
    private static final Map<String, Field> FIELDS = new ConcurrentHashMap<>();
    private static final Map<String, Boolean> FIELD_MISS = new ConcurrentHashMap<>();

    private Reflect() {
    }

    public static Object call(Object target, String method, Object... args) {
        if (target == null) {
            return null;
        }
        Method m = findMethod(target.getClass(), method, args);
        if (m == null) {
            return null;
        }
        try {
            return m.invoke(target, args);
        } catch (Throwable t) {
            return null;
        }
    }

    public static Object field(Object target, String name) {
        if (target == null) {
            return null;
        }
        Class<?> c = target.getClass();
        String key = c.getName() + "#" + name;
        if (Boolean.TRUE.equals(FIELD_MISS.get(key))) {
            return null;
        }
        Field f = FIELDS.computeIfAbsent(key, k -> {
            for (Class<?> k2 = c; k2 != null; k2 = k2.getSuperclass()) {
                try {
                    Field fd = k2.getDeclaredField(name);
                    fd.setAccessible(true);
                    return fd;
                } catch (NoSuchFieldException ignored) {
                } catch (Throwable fatal) {
                    break;
                }
            }
            FIELD_MISS.put(key, Boolean.TRUE);
            return null;
        });
        if (f == null) {
            return null;
        }
        try {
            return f.get(target);
        } catch (Throwable t) {
            return null;
        }
    }

    private static Method findMethod(Class<?> c, String name, Object[] args) {
        String key = c.getName() + "#" + name + "/" + (args == null ? 0 : args.length);
        if (Boolean.TRUE.equals(METHOD_MISS.get(key))) {
            return null;
        }
        if (METHODS.containsKey(key)) {
            return METHODS.get(key);
        }
        // 沿父类链自底向上找“可访问”的声明：JPMS 下非导出包（如
        // sun.net.www.protocol.http）的具体类不可反射，但其导出父类
        // （java.net.HttpURLConnection）上的同一方法签名可以
        for (Class<?> k = c; k != null; k = k.getSuperclass()) {
            for (Method m : k.getDeclaredMethods()) {
                if (m.getName().equals(name) && m.getParameterCount() == (args == null ? 0 : args.length)) {
                    if (m.trySetAccessible()) {
                        METHODS.put(key, m);
                        return m;
                    }
                }
            }
        }
        METHOD_MISS.put(key, Boolean.TRUE);
        return null;
    }
}
