# 远程历史缓存校验

远程访问的 `load_session_page` 和 `load_remote_session_page` 继续使用 `beforeSeq` 和 `nextBefore` 翻页。客户端读取最新页时可选传入 `historyRevision`，首次传空字符串，之后传入同一会话和相同分页参数下最近收到的版本标识。

- 最新页有变化时返回完整历史页和新的 `historyRevision`。标识覆盖消息、分页游标和附加的使用量与子代理记录。
- 标识匹配时返回 `historyUnchanged: true`、相同的 `historyRevision`、原来的 `nextBefore` 和空的 `messages` 数组。客户端使用本地已有的历史页，不替换其内容。
- 读取较早页或未指定版本标识时保持原有响应格式。旧主机忽略此参数，客户端应按普通历史页处理未包含标识的响应。

Web 客户端为最新页保存有限数量的内存缓存，按会话、远程路径和分页大小区分。确认响应使用对应的完整缓存页；较早页继续使用原有分页请求。缓存采用容量限制，并在每次读取时由主机校验版本。
