package mini.apm.agent.instrument;

/** 一条埋点声明：类内部名 + 方法名 + 方法描述符。 */
public record Pointcut(String type, String className, String methodName, String methodDesc,
                       String configKey) {

    public static Pointcut of(String type, String className, String methodName, String methodDesc) {
        return new Pointcut(type, className, methodName, methodDesc, "pointcut." + type);
    }
}
