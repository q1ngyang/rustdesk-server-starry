# Starry 1.1.16-patch-v1.3.3 维护候选

[English](RELEASE-NOTES-patch-v1.3.3.md)

本地 Linux amd64 构建，尚未批准发布，无 registry 摘要。config v4 及 UI schema、Control v1、Relay Quality v1、Relay Telemetry v1 与 1.3.0 正式摘要逐字节一致。Agent 返回 peer_registry 2。保留可选功能的关闭态。官方桌面端交换主被控时可以保持各自的 WebSocket 设置。

## 首装中心

需要账号和管理页面时使用 Kessoku 联合 Compose。填写 STARRYDESK_API_DOMAIN 和 STARRYDESK_HBBS_DOMAIN，可选 STARRYDESK_HOME。指定核验过的本地镜像，执行 `docker compose up -d`。安装器负责首次渲染、内部证书、服务身份、实例 ID 和公钥导出。只在首次通过本机受保护的密码文件设置管理员密码。依次检查登录、客户端设置和节点列表。仅可选浏览器客户端需要第三个来源。

独立部署先加载镜像。在开发盘的私有副本根目录执行以下命令，替换 desk.example.com。中心示例将仓库名和标签分开传入。

```sh
export STARRY_IMAGE=starry-dev STARRY_VERSION=b8294271cda6
cd examples/center
umask 077
mkdir -p data/server/starry
test ! -e data/server/starry/config.yaml &&
  sed 's/rustdesk.example.com/desk.example.com/g' ../../config/config.single-host.yaml > data/server/starry/config.yaml
docker compose run --rm --no-deps hbbs rustdesk-utils init-identity
docker compose up -d
docker compose exec -T hbbs sha256sum /root/id_ed25519.pub
docker compose logs hbbs hbbr
```

持久化 /root。初始化只打印公钥。原始密钥对保留在服务权限域内，权限 0600。向 API 单独提供只读公钥副本。缺少一半、配对错误或已有数据库却丢失身份时，停机恢复配套目录，禁止补生成单个文件。

先检查前台进程、两个身份文件及 `rustdesk-utils hbbs-ready`（本地 TCP 21116），再用原生端注册。HBBS 基准端口 P=21116，使用 TCP P−1、TCP/UDP P 和 WebSocket P+2。HBBR 使用 TCP Q=21117 和 WebSocket Q+2。独立模板准备好后开启 websocket_signal.enabled。HTTPS API 转至 21114，/ws/id 转 21118，/ws/relay 转 21119。后端端口留在内网。WSS 未就绪时依次检查 DNS、证书信任和 Upgrade 转发，HBBS 会在有界退避后重试。以 WSS 注册、首帧和远端输入确认可控。

## 扩容和移除

第二台机器使用[独立中继示例](../../examples/relay/compose.yaml)，沿用相同镜像设置。RUSTDESK_PUBLIC_KEY 填中心公钥，显式设置 RELAY_MAX_SESSIONS 和 RELAY_TOTAL_BANDWIDTH。执行 `docker compose up -d`。relay2.example.com:21117 和 /ws/relay 必须落在同一 HBBR。限制管理路径 /ws/telemetry 的访问并指向同一 WebSocket 后端。设置 RELAY_TELEMETRY_SECRET_FILE=/root/starry/relay2.secret，在中心另行部署相同的受保护文件（32–1024 字节）。每节点独立，使用 TLS。客户端只接收数据路径。

中心 relay_servers 追加 relay2.example.com:21117，websocket_signal.relay_health.endpoints 追加以下条目。旧节点可改用 /ws/relay 并省略密钥引用。

```yaml
- relay: relay2.example.com:21117
  url: wss://relay2.example.com/ws/telemetry
  telemetry_secret_file: /root/starry/relay2.secret
```

先校验再应用。检查 ID 重复、节点池漏配、地址端口偏差。在目标 HBBR 日志核对实际混合配对。记录中心实例、公开 Relay ID、配置代次及健康快照。process_instance_id 改变后重新计算进程计数差值。改名、移除后重新加入按清单变更处理。只在同一进程内比较观测时间和序号。活跃、待配对、容量和带宽为当前值，拒收为累计值。探测时延以毫秒表示，仅反映探测路径。未知值留空。

Mixed 要求两个通道都可达。新鲜的排空或拒收状态会阻止新选择，模拟同样排除。遥测过期退出质量判断，普通回退仍可能选中。模拟不预留资源。下线时在中继机创建 data/starry/hbbr.draining，确认下一次采样和新连接去向，等待旧会话结束，同时移除端点和节点池引用，再停止对应 HBBR。删除标记可重新接收。既有连接不迁移。

## 管理和恢复

参见 [Agent 示例](../examples/control-agent/README.zh-CN.md)。使用 Linux host 或共享网络命名空间，保留本地控制 127.0.0.1:21115 和 Agent mTLS 127.0.0.1:21120。HBBS 读取 STARRY_LOCAL_CONTROL_TOKEN_FILE。Agent 使用 UID 65532，需能读取相同令牌、服务 JWKS、TLS 文件和只读配置，持久化可写的 /control-state（instance-id 和历史）。核对客户端 URI SAN、服务令牌受众和预期实例，读取能力、状态、节点和分配模拟。按服务与证书合并轮询，429 后稍候重试。

写入需显式启用 config.write_enabled，仅向 Agent 开放配置目录写权限，按需授予 starry.config 前缀下的 validate、plan、apply 和 rollback 作用域。校验后对照当前 ETag 审核计划，应用一次，回读操作结果、代次和审计。回滚用修订 ID 与当前 ETag。发生漂移先对照生效值，保持单一写入者。

从 1.3.0 升级时停写并备份整套配置、身份、Agent 状态和匹配的数据库。先升级 HBBR，再升级 HBBS 和配套 Agent，最后迁移 Kessoku 并启动 API。回退时停写、保留失败副本，从同一备份恢复旧 API 和数据库、HBBS 和 Agent、HBBR。复核指纹、代次、登录和远控。1.3.1 预览部署先清点专有配置与数据差异，不支持自动降级。

S6 应以前台方式监管 /usr/bin 下的 hbbs、hbbr、starry-control-agent，收集标准输出和错误，发送 SIGTERM 后等待退出。初始化使用 rustdesk-utils。HBBS 和 HBBR 显示上游 1.1.16，补丁身份核对 OCI revision、version 与 `starry-control-agent --version-json`。`starry-control-agent --check-config FILE` 只检查结构，合法返回 0，非法或不可读返回 2。启动仍需真实凭据。本次 Debian 13 本地镜像依赖 glibc 和 libgcc。后续镜像逐一核对加载器与依赖，不能套用 Alpine 的 musl 路径。在检出目录执行 `python3 -B scripts/write_development_summary.py IMAGE NEW_FILE` 生成本地身份记录，正式锁另行管理。

## 本地复现

使用干净维护检出。SERVER 指向包含 hbb_common 的本地上游检出，SRC 和 STAGE 为开发盘上两个独立空目录，沿用 CARGO_TARGET_DIR。本次镜像源为 b8294271cda6，后续测试和文档提交使用自身的 revision 及标签。Debian 配方仅用于本地验证。

```sh
git -C "$SERVER" archive 73523b31cfd25d77dee862e6fc9f5e1fb5e485ef | tar -x -C "$SRC"
git -C "$SERVER/libs/hbb_common" archive 83419b6549636ee39dacef7776c473f5802e08d6 | tar -x -C "$SRC/libs/hbb_common"
python3 -B scripts/apply_overlay.py "$SRC"
(cd "$SRC" && cargo build --locked --release --bins)
mkdir "$STAGE/bin"
for f in hbbs hbbr rustdesk-utils starry-control-agent
do
  cp "$CARGO_TARGET_DIR/release/$f" "$STAGE/bin/"
done
cp /etc/ssl/certs/ca-certificates.crt "$STAGE/"
revision=$(git rev-parse HEAD)
docker build --network none -f docker/Dockerfile.dev --build-arg REVISION="$revision" --build-arg VERSION="1.1.16-patch-v$(cat PATCH_VERSION)" -t "starry-dev:$(git rev-parse --short=12 HEAD)" "$STAGE"
python3 -B scripts/test_identity.py "$STAGE/bin/rustdesk-utils"
(cd "$SRC" && cargo test --release --locked --test websocket_signal --no-run)
```

双节点验证需要 openssl、socat 和独立网络命名空间，其中仅启用回环并增加 192.0.2.33/32。从开发盘私有目录执行 `python3 -B "$PATCH/scripts/test_two_relays.py" "$STAGE/bin" "$TEST_BIN" run1`。PATCH 是本仓库，TEST_BIN 是上一步 Cargo 输出的测试可执行文件。检查待配对、排空、迟到请求拒收、旧会话、单路故障、重启和恢复。生成的密钥留在私有目录，只分享核对过的 JSON 和 landed 文件。
