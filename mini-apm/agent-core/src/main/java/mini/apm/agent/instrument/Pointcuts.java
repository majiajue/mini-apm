package mini.apm.agent.instrument;

import java.util.List;

/** 第一期内置埋点清单（对齐设计文档 5.3）。 */
public final class Pointcuts {

    private static final String HTTP_SERVER_CLASS = "jakarta/servlet/http/HttpServlet";
    private static final String HTTP_SERVER_DESC =
            "(Ljakarta/servlet/ServletRequest;Ljakarta/servlet/ServletResponse;)V";
    private static final String TOMCAT_SERVER_CLASS = "org/apache/catalina/core/StandardEngineValve";
    private static final String TOMCAT_SERVER_DESC =
            "(Lorg/apache/catalina/connector/Request;Lorg/apache/catalina/connector/Response;)V";

    private static final String H2_PS = "org/h2/jdbc/JdbcPreparedStatement";
    private static final String H2_STMT = "org/h2/jdbc/JdbcStatement";

    private static final String MYSQL_PS = "com/mysql/cj/jdbc/ClientPreparedStatement";
    private static final String MYSQL_STMT = "com/mysql/cj/jdbc/StatementImpl";
    private static final String PG_PS = "org/postgresql/jdbc/PgPreparedStatement";
    private static final String PG_STMT = "org/postgresql/jdbc/PgStatement";

    private static final String HTTP_CLIENT_CLASS =
            "sun/net/www/protocol/http/HttpURLConnection";

    public static final List<Pointcut> ALL = List.of(
            // Tomcat engine 包含应用执行和容器的错误页分发，返回时才能读取同步响应状态。
            new Pointcut("http-server-tomcat", TOMCAT_SERVER_CLASS, "invoke", TOMCAT_SERVER_DESC, "pointcut.http-server"),
            // Servlet 保留原始异常，并为没有 Tomcat 入口的 Servlet 容器提供回退。
            Pointcut.of("http-server", HTTP_SERVER_CLASS, "service", HTTP_SERVER_DESC),
            // The no-arg borrow delegates to this overload. Instrument exactly once.
            Pointcut.of("hikari", "com/zaxxer/hikari/pool/HikariPool", "getConnection", "(J)Ljava/sql/Connection;"),
            // JDBC：H2 Statement/PreparedStatement 的执行方法
            Pointcut.of("jdbc", H2_PS, "executeQuery", "()Ljava/sql/ResultSet;"),
            Pointcut.of("jdbc", H2_PS, "executeUpdate", "()I"),
            Pointcut.of("jdbc", H2_PS, "execute", "()Z"),
            Pointcut.of("jdbc", H2_PS, "executeLargeUpdate", "()J"),
            Pointcut.of("jdbc", H2_STMT, "executeQuery", "()Ljava/sql/ResultSet;"),
            Pointcut.of("jdbc", H2_STMT, "executeUpdate", "()I"),
            Pointcut.of("jdbc", H2_STMT, "execute", "()Z"),
            Pointcut.of("jdbc", H2_STMT, "executeLargeUpdate", "()J"),
            // JDBC：MySQL Connector/J
            Pointcut.of("jdbc", MYSQL_PS, "executeQuery", "()Ljava/sql/ResultSet;"),
            Pointcut.of("jdbc", MYSQL_PS, "executeUpdate", "()I"),
            Pointcut.of("jdbc", MYSQL_PS, "execute", "()Z"),
            Pointcut.of("jdbc", MYSQL_STMT, "executeQuery", "(Ljava/lang/String;)Ljava/sql/ResultSet;"),
            Pointcut.of("jdbc", MYSQL_STMT, "executeUpdate", "(Ljava/lang/String;)I"),
            Pointcut.of("jdbc", MYSQL_STMT, "execute", "(Ljava/lang/String;)Z"),
            // JDBC：PostgreSQL
            Pointcut.of("jdbc", PG_PS, "executeQuery", "()Ljava/sql/ResultSet;"),
            Pointcut.of("jdbc", PG_PS, "executeUpdate", "()I"),
            Pointcut.of("jdbc", PG_PS, "execute", "()Z"),
            Pointcut.of("jdbc", PG_STMT, "executeQuery", "(Ljava/lang/String;)Ljava/sql/ResultSet;"),
            Pointcut.of("jdbc", PG_STMT, "executeUpdate", "(Ljava/lang/String;)I"),
            Pointcut.of("jdbc", PG_STMT, "execute", "(Ljava/lang/String;)Z"),
            // Request bodies can commit the headers before the first response read.
            new Pointcut("http-client-write", HTTP_CLIENT_CLASS, "getOutputStream",
                    "()Ljava/io/OutputStream;", "pointcut.http-client"),
            Pointcut.of("http-client", HTTP_CLIENT_CLASS, "getInputStream", "()Ljava/io/InputStream;"));

    private Pointcuts() {
    }

    /** 该类命中的埋点（按配置开关过滤）。 */
    public static List<Pointcut> forClass(String internalName, java.util.function.Predicate<String> enabled) {
        return ALL.stream()
                .filter(p -> p.className().equals(internalName))
                .filter(p -> enabled.test(p.configKey()))
                .toList();
    }
}
