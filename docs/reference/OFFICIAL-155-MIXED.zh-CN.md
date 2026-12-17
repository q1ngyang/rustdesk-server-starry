# 官方 RustDesk 1.5.5 混合连接实测

[English](OFFICIAL-155-MIXED.md) · 2026-12-13 · Linux x86_64

**一端开 WebSocket，另一端关闭，两边都可以发起控制。** 已在原版 1.1.16-patch-v1.3.0 和维护提交 73fd787 上验证。两端无需同步切换，普通桌面对桌面连接也无需依赖 Kessoku 新版本。固定走 WSS 的机器仍须能到达 WSS 服务，原生端仍须能到达原生端口。

## 先核对现有部署

1. 在 HBBS 的现有配置中启用 `websocket_signal.enabled`，默认关闭。保留已有版本、鉴权、代理和遥测配置。每个候选 HBBR 使用一致的域名与端口，既在原生在线列表里，也通过 WSS 健康检查。健康尚未就绪时可能拒绝注册，本轮冷启动出现过一次，客户端自动重试后恢复。
2. 例中 A 端勾选 WebSocket，B 端不勾选。两边 ID 服务器都填 `signal.example.com:21116`，使用匹配的公钥。配置有效的 HTTPS API 地址，使官方客户端用域名生成 WSS 地址。中继覆盖留空，让 HBBS 指派。需要覆盖时，先核对两端与服务端公布的地址完全一致。不要把域名直接换成 IP，官方 1.5.5 对 IP 采用不同的端口和路径规则。
3. 原生侧保留 21116/TCP 与 UDP、21117/TCP 和原有 21115/TCP 服务。TLS 代理将 `wss://signal.example.com/ws/id` 转至 HBBS 21118，将 `wss://relay.example.com/ws/relay` 转至 HBBR 21119。保留路径和 WebSocket 升级，使用受信任证书。只信任实际代理地址。HTTP 101 只能证明升级成功。
4. **原生中继和 WSS 中继必须落到同一个 HBBR 进程。** 若域名后有多台机器，给每个中继独立域名或保证同一配对到同一后端。普通轮询可能把两个连接分开。混合连接占用中继带宽。与 LAN 直连的延时和流量不同。
5. 无人值守仍要事先设置被控端的常驻服务与获准的认证方式。保留现场登录和二次验证策略。先在有人值守时验证两方向首帧、输入、断开、重连，再做断网恢复和重启验收。

下面是本次单机反代实验的相关字段。域名为占位符，已有 v4 配置只需核对对应字段。已配置带认证的遥测时保留其端点和密钥文件。详见[配置参考](../wiki/configuration/ZH-CN-Configuration-Reference.md)。

```yaml
version: 3
relay_servers:
  - relay.example.com:21117
websocket_signal:
  enabled: true
  trusted_proxies: [127.0.0.1/32]
  relay_health:
    interval_seconds: 5
    timeout_ms: 2000
    success_threshold: 1
    failure_threshold: 1
    endpoints:
      - relay: relay.example.com:21117
        url: wss://relay.example.com/ws/relay
```

## 可复核的结果

每版用两个隔离 X11 桌面，A 使用 WSS，B 使用原生信令和 TCP 中继。不在被控端点击接受，使用一次性实验环境中预置的独立固定密码，在控制端正常登录。先 A 控制 B，断开后 B 控制 A。所有行均记录 HBBR 配对和首帧，点击计算器后核对两端对应数字。截图中仅有模拟设备和测试数据。

| Starry | 方向 | 控制端首帧时间（新加坡时间） | 画面与输入 |
| --- | --- | --- | --- |
| 1.3.0 · abf1dbcf | A → B | 03:03:05 | [控制窗口](official-155/ab130.png) · [受控端 723](official-155/btarget130.png) |
| 1.3.0 · abf1dbcf | B → A | 03:03:43 | [控制窗口](official-155/ba130.png) · [受控端 921](official-155/atarget130.png) |
| 维护提交 73fd787 | A → B | 03:00:03 | [控制窗口](official-155/ab.png) · [受控端 723](official-155/btarget.png) |
| 维护提交 73fd787 | B → A | 03:01:25 | [控制窗口](official-155/ba.png) · [受控端 921](official-155/atarget.png) |

* [官方 1.5.5](https://github.com/rustdesk/rustdesk/releases/tag/1.5.5) Linux x86_64 deb 的 SHA-256 为 `351ad84e10042e061170287ef5332c9fd8d2c8a41596441ea1fefbc452f4f26f`。两端运行解包后的原始客户端，均自报 1.5.5。参见[官方连接选择](https://github.com/rustdesk/rustdesk/blob/c8fcee54fa301850cbe22190e0c2dc38ba4f67bf/src/rendezvous_mediator.rs#L1097-L1148)和[域名转换](https://github.com/rustdesk/hbb_common/blob/4aa4ed26519b15ede45ca3fa5b955c687b4cd3ae/src/websocket.rs#L471-L535)。
* 两版由同一 rustdesk-server `73523b31`、hbb_common `83419b65` 和各自 overlay 构建。原版已支持 Mixed。维护分支让 HBBR 的查找和入队成为单个操作，传递官版强制中继字段，保留旧端兼容信号。普通重试在 30 秒内复用仍合格的选择，受目标注册、来源 IP、传输方向、健康度、GEO 和配置代次约束，上限 4096 条。服务端不会替客户端改写已选定的中继。
* 维护版另通过 4 项选择测试、11 项协议测试、HBBS 双向混合测试及 HBBR 两种先后顺序和 8 轮同时发送。多中继变化只做了单元测试。现场升级可先 HBBR 后 HBBS，回退时还原成套 1.3.0 程序与配置，复验这两条路径。
* 这是无外网、单中继、受控的 Linux 实验。桌面试验未连接业务 API，代理对审计请求返回 404。容器缺少正常的系统登录会话，人工点击批准未验收。尚未覆盖生产鉴权、Windows、macOS、手机、锁屏、重启后无人值守或公网长稳。
