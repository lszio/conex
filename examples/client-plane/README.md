# Client 平面样例:两个无头 ui 客户端互致问候 + 同组共享文件

两个独立的无头客户端进程(client-a、client-b,Bun)以 **ui 角色**接入真实
conex-host,完成"互相发现 → 问候(自动应答与提问两种)→ A 上传文件 →
B 收推送、下载比对 → 状态断言 → A 离开 → B 确认回收"的完整闭环。二者互不
依赖,只经中心路由;每步输出一行结构化 JSON 事件,供人工与门禁套件
(`cargo xtask e2e --suite client-plane`)读取。

ui 角色与 Bearer 的区别是本样例的主旨:`client/*` 方法族、`connection/list`
与 `/web/files` 全部要求 ui 角色;service/agent 角色的 Bearer 在这些方法上
被明确拒绝。ui 接入配方(四步,全部在 `client-a.ts`/`client-b.ts` 里):

1. `POST /web/login` 带 `Authorization: Bearer <ui-token>` + `Origin` →
   `Set-Cookie`(会话 cookie);
2. `GET /web/session` 带 cookie + `Origin` → `{"csrf": ...}`;
3. SDK `ConexWsClient` 内部 `POST /tickets` 带 cookie + `Origin` +
   `x-csrf-token` → `{ticket, linkId}`(每张票一条独立链路,即一个"客户端");
4. WSS 升级 `ws://host/wss?ticket=...`,`Origin` 头必须与会话一致 →
   `conex/hello` → `conex/ready`。之后 `client/profile` 设
   displayName/group 才可被同组寻址(组是隔离边界:组外不可见、问候被拒、
   文件 404)。

## 文件

| 文件 | 作用 |
|---|---|
| `host.toml` | 开发专用 host 配置:监听 `127.0.0.1:8790`,两个 **ui 角色** token 摘要,`web_origin`,P1 根与 share 根落 `.runtime/` |
| `client-a.ts` | 无头客户端 A:发现 B → ask=false 问候(自动应答)→ 应答 B 的 ask=true 提问 → HTTP 上传文件 → 断言 `client/status` → 等 B 的 `phase:"done"` 提问 → 断开退出 |
| `client-b.ts` | 无头客户端 B:发现 A → 记录 A 的问候 → 向 A 发 ask=true 提问并断言 answer → 收 `conex/share-changed` 推送 → 列表+下载逐字节比对 → 断言 `client/status` → 发 `phase:"done"` → 等 `clientsOnline=1` → 断开退出 |
| `.gitignore` | 忽略 `.runtime/`(host 运行时落盘) |

## 令牌与摘要

每个客户端的令牌由环境变量 `CONEX_TOKEN` 提供,进程与日志从不输出明文。
中心 `host.toml` 只保存摘要(64 位小写十六进制 SHA-256):

```sh
printf %s "$TOKEN" | shasum -a 256
```

`host.toml` 中的两个摘要来自开发专用明文(**不是秘密,仅限本机开发**):

| principal_id | role | 开发明文 | token_hash |
|---|---|---|---|
| `client-a` | `ui` | `conex-client-plane-dev-token-a` | `e3dd42fc…9a7a` |
| `client-b` | `ui` | `conex-client-plane-dev-token-b` | `870f737e…75a5` |

换用自己的令牌:按上式生成摘要替换 `host.toml`,并把明文放进启动环境。
ui 会话的准入不是 token 本身而是换票链:token 只在 `POST /web/login` 出现
一次,之后全程走 cookie + CSRF + 逐票升级。

## 运行

前提:`cargo build -p conex-host`、Bun 已安装。无第三方 npm 依赖(SDK 的
`dependencies` 只有 @bufbuild/protobuf 与 multiformats;本样例用 Bun 内建
WebSocket 的 headers 选项带 Origin,不需要 `ws` 包)。

终端 1 —— 中心(在仓库根目录启动,相对 root 路径按启动目录解析):

```sh
cargo run -p conex-host -- examples/client-plane/host.toml
```

终端 2 —— 客户端 A:

```sh
CONEX_URL=http://127.0.0.1:8790 \
CONEX_TOKEN=conex-client-plane-dev-token-a \
CONEX_NAME=client-a \
CONEX_GROUP=dev-lounge \
CONEX_PEER=client-b \
bun run examples/client-plane/client-a.ts
```

终端 3 —— 客户端 B(先或后启动均可,两侧都会等对方上线):

```sh
CONEX_URL=http://127.0.0.1:8790 \
CONEX_TOKEN=conex-client-plane-dev-token-b \
CONEX_NAME=client-b \
CONEX_GROUP=dev-lounge \
CONEX_PEER=client-a \
bun run examples/client-plane/client-b.ts
```

两侧都输出 `done` 后进程自行退出(host 继续运行,Ctrl-C 结束)。

## 期望输出事件序列

每行一个 JSON 对象,`event` 词汇照 s1 样例惯例(`start`/`session`/`ready`/
`profile`/`discover`/`hello`/`hello-question`/`hello-answered`/`upload`/
`share-changed`/`files-listed`/`downloaded`/`status`/`bye-*`/`peer-gone`/
`done`/`error`)。一次完整运行(2026-11-18 实测,详见
`docs/verification/client-plane.md`):

client-a:

```text
{"event":"start", ...}
{"event":"session", ...,"role":"ui","principalId":"client-a"}
{"event":"ready", ...,"linkId":"SSYmwcJCxhQ"}
{"event":"profile", ...,"displayName":"client-a","groupKey":"b8db1d4788d2ab88"}
{"event":"discover", ...,"target":"p5ID7jm1sc8","peerName":"client-b"}
{"event":"hello", ...,"ask":false,"reply":"pong","roundTripMs":"0"}
{"event":"hello-question", ...,"fromName":"client-b","text":"what is your status?"}
{"event":"hello-answered", ...,"answer":{"status":"online",...,"answeredBy":"client-a"}}
{"event":"upload", ...,"fileId":"f1","name":"client-plane-notes.txt","bytes":2448}
{"event":"status", ...,"clientsOnline":"2","group":{"clientsOnline":"2","roundTrips":"4","filesShared":"1","sharedBytes":"2448"}}
{"event":"bye-received", ...,"phase":"done"}
{"event":"done","client":"client-a"}
```

client-b:

```text
{"event":"hello-received", ...,"fromName":"client-a","text":"hello from client-a","ask":false}
{"event":"hello-question", ...,"ask":true,"answer":{"answeredBy":"client-a",...},"roundTripMs":"0"}
{"event":"share-changed", ...}
{"event":"files-listed", ...,"count":1,"name":"client-plane-notes.txt","owner":"client-a"}
{"event":"downloaded", ...,"bytes":2448,"matches":true}
{"event":"status", ...,"clientsOnline":"2","group":{"clientsOnline":"2","roundTrips":"4","filesShared":"1","sharedBytes":"2448"}}
{"event":"bye-sent", ...}
{"event":"peer-gone", ...,"clientsOnline":"1","filesShared":"0"}
{"event":"done","client":"client-b"}
```

脚本内断言(任一失败输出 `error` 并以非零码退出):

- ask=false 问候必须被对端 SDK 自动应答(`reply==="pong"`);
- ask=true 的 answer 必须逐字段回到发送方(`answeredBy` 指名应答进程);
- B 收到 `conex/share-changed` 推送后才列表(推送而非轮询;轮询仅兜底);
- 下载字节与 A 上传逐字节一致;
- `client/status`:上线时 `clientsOnline="2"`、本组 `filesShared≥1`、
  `sharedBytes≥上传字节数`、`roundTrips≥2`(uint32/uint64 以十进制字符串
  过 JSON 面);A 断开后 `clientsOnline="1"` 且 A 的文件随其链路被回收
  (`filesShared="0"`,共享项只在属主在线期间存活);
- `roundTripMs="0"` 是亚毫秒环回的真实测量值,含义是"<1 ms"而非未测量。

## 无头环境 Origin/Cookie 处理的实验结论

浏览器里 cookie 由页面带入、Origin 由浏览器自动加;无头客户端要自己补齐。
针对本仓库宿主(host.toml 原样启动)实测:

1. **Bun 的 fetch 接受显式设置的受限头**。`cookie` 与 `origin` 手工放进
   `Headers` 后随请求发出,`/web/login`、`/web/session`、`/tickets`、
   `/web/files`(含 `x-csrf-token`/`x-conex-link-id`/`x-conex-file-name`)
   全部按预期通过;`credentials: "include"` 在 Bun 里无 cookie jar 语义,
   但不影响手工头。SDK 侧经 `ConexWsClient` 的 `fetch` 选项注入该包装
   (getTicket 一并覆盖)。
2. **Bun 的 WebSocket 接受 options 对象带 headers**。
   `new WebSocket(url, { headers: { origin } })`(SDK 的 `createWebSocket`
   逃生口)能把 `Origin` 带上 WSS 升级请求,宿主的票绑定 Origin 校验通过。
   DOM 类型只声明 protocols 参数,故示例里做了显式 cast。
3. **结论:本示例零第三方依赖**。Node.js 环境下原生 WebSocket 不带
   headers 选项,退路是把 `createWebSocket` 换成 npm `ws` 包
   (`new WebSocket(url, { headers })`,仅示例目录 devDependency,SDK 本身
   不加依赖);若某运行时的 fetch 拒绝受限头,退路是 node:http/undici 实现
   同一 `fetch` 签名——SDK 的 `fetch` 选项就是为此留的接缝。
4. 访客路径(`GET /web/session` 无 cookie 自发访客会话)同样可用
   (宿主需配置 `[web_guest]`),那是落地页的匿名路径;本示例走 ui token
   登录路径,因为示例惯例要求令牌与摘要,且这是真实产品的 ui 准入路径。
   两条路径发的都是 ui 会话,client/* 行为完全一致。

## 已知边界

- 组外隔离(第三客户端不同组:`client/list` 只见自己、`client/hello`
  Forbidden、文件 404、`conex/share-changed` 不推送)由门禁套件
  `xtask/src/client_plane_e2e.rs` 断言,示例脚本不铺排第三进程。
- 分块上传(`/web/files/uploads/*`)、Range 预览与 304/ETag 轮询语义属
  宿主既有测试(`crates/conex-host/tests/share.rs`)覆盖面,示例只走
  一次性 `POST /web/files` 与整段下载。
