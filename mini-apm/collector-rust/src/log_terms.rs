//! Small observability lexicon. Greedy longest-match on Han runs, keeping
//! unknown fragments and identifiers intact. Only used for opt-in searches.
use std::{collections::HashSet, sync::LazyLock};

const WORDS: &str = "
服务 服务端 客户端 网关 接口 路由 资源 系统 应用 实例 集群 容器 节点 主机 地址 端口
日志 链路 追踪 请求 响应 参数 状态 状态码 返回 调用 执行 访问 耗时 延迟 超时 中断 限流 熔断
连接 连接池 断开 拒绝 建立 关闭 重连 重试 网络 异常 报错 错误 失败 成功 警告 无效 非法
线程 线程池 阻塞 队列 堆积 堆栈 内存 溢出 不足 磁盘 空间 满载 崩溃 负载 性能 指标
数据库 缓存 消息 消息队列 事务 提交 回滚 查询 写入 读取 更新 删除 插入 锁定 死锁 获取
订单 处理 创建 加载 上下文 库存 商品 用户 支付 退款 金额 余额 扣减 数量 编号 详情 任务 调度
操作 校验 验证 导入 导出 批次 文件 上传 下载 解析 序列化 反序列化 后台 对账 步骤
登录 登出 认证 鉴权 授权 权限 令牌 证书 过期 密码 拒绝访问 安全 审计 数据 同步 配置 启动
监控 告警 采集 上报 归档 压缩 分区 索引 切换 核验 初始化 重启 停止 运行 恢复 清理";
static WORDS_BY_NAME: LazyLock<HashSet<&str>> =
    LazyLock::new(|| WORDS.split_whitespace().collect());

fn han_run(mut run: &str, out: &mut Vec<String>) {
    let mut unknown = String::new();
    while !run.is_empty() {
        let word = run
            .char_indices()
            .skip(1)
            .map(|(i, _)| i)
            .chain([run.len()])
            .take(4)
            .map(|i| &run[..i])
            .filter(|s| WORDS_BY_NAME.contains(s))
            .last();
        if let Some(w) = word {
            if !unknown.is_empty() {
                out.push(std::mem::take(&mut unknown));
            }
            out.push(w.to_owned());
            run = &run[w.len()..];
        } else {
            let ch = run.chars().next().unwrap();
            unknown.push(ch);
            run = &run[ch.len_utf8()..];
        }
    }
    if !unknown.is_empty() {
        out.push(unknown);
    }
}

pub fn segment(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for mut chunk in
        text.split(|c: char| c.is_whitespace() || "。，、；：！？,;:!?（）【】".contains(c))
    {
        while !chunk.is_empty() {
            let chinese = super::log_hints::han(chunk.chars().next().unwrap());
            let end = chunk
                .find(|c| super::log_hints::han(c) != chinese)
                .unwrap_or(chunk.len());
            let run = &chunk[..end];
            if chinese {
                han_run(run, &mut out)
            } else {
                out.push(run.to_owned());
            }
            chunk = &chunk[end..];
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn longest_match_preserves_unknown_names_and_codes() {
        assert_eq!(
            segment("星河订单处理失败，连接池超时 HTTP-500"),
            ["星河", "订单", "处理", "失败", "连接池", "超时", "HTTP-500"]
        );
        assert_eq!(segment("库存不足，用户42"), ["库存", "不足", "用户", "42"]);
    }
}
