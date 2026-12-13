package mini.apm.agent;

import mini.apm.agent.trace.Tracer;
import mini.apm.bridge.Bridge;

/** Bridge 实现：把织入的 enter/exit 路由到链路和连接池采集器。 */
final class AgentBridge implements Bridge.Impl {

    @Override
    public Object enter(String type, Object target, Object[] args) {
        if (Tracer.isSuppressed()) {
            return null;
        }
        switch (type) {
            case "http-server":
            case "http-server-tomcat": {
                Object req = args != null && args.length > 0 ? args[0] : null;
                Object resp = args != null && args.length > 1 ? args[1] : null;
                return Tracer.httpServerEnter(req, resp, target, "http-server-tomcat".equals(type));
            }
            case "http-client-write":
                return Tracer.httpWriteEnter(target);
            case "http-client":
                return Tracer.httpClientEnter(target);
            case "hikari":
                return HikariPools.enter(target);
            case "jdbc":
                return Tracer.jdbcEnter(target, args != null && args.length > 0 && args[0] instanceof String s ? s : null);
            default:
                return null;
        }
    }

    @Override
    public void exit(Object span, Object result) {
        if (Tracer.isSuppressed()) {
            return;
        }
        if (span instanceof HikariPools.Borrow borrow) borrow.finish(null);
        else Tracer.exit(span, result);
    }

    @Override
    public void exitWithError(Object span, Throwable t) {
        if (Tracer.isSuppressed()) {
            return;
        }
        if (span instanceof HikariPools.Borrow borrow) borrow.finish(t);
        else Tracer.exitWithError(span, t);
    }
}
