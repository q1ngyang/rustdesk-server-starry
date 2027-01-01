# 1.4.1 隔离复验记录

[English](PATCH-141-REPLAY.md) · [接口、开关及回退](../releases/RELEASE-NOTES-patch-v1.4.1.zh-CN.md) · [逐项观测](../releases/patch-v1.4.1-linux-amd64.json) · [C01–C03](../../contracts/patch/v1/compatibility.json)

## 向 S6 提供本地开发程序

下方原始测试记录采用宿主 GNU 工具链。在较新的主机上重建会引入旧系统无法加载的 glibc 符号。交付前另用 CI 相同的 x86_64-unknown-linux-musl 目标。准备 Rust 1.97.1 的目标标准库、musl-gcc、readelf、Python 3.11+ 和离线依赖。核对生成源码后，使用开发盘上独立的生成树副本执行以下命令。输出目录须不存在。不得替换旧归档、修改发行状态或把本地摘要作为 OCI 摘要。

```bash
bash scripts/build_amd64_dev.sh "$W/new" "$W/amd64-dev"
(cd "$W/amd64-dev" && sha256sum -c SHA256SUMS)
```

离线复建时固定编译器、目标、链接器和依赖包。先配置 Cargo 使用解包后的本地依赖目录，再把 `STARRY_VENDOR_DIR` 设为开发盘上的这份目录，并取消 `RUSTFLAGS` 和 `CARGO_ENCODED_RUSTFLAGS` 后执行上面的命令。脚本检查 Cargo 实际使用的源码，并在程序内将本机路径映射为固定名称。换全新的源码、依赖和目标目录再构建一次，逐一核对四项 SHA-256。普通开发构建可不设该变量。

## 固定输入

解压同组归档，在包根目录执行下列检查。它们核对本地文件与观测，包括失败样本。摘要清单未签名。

```bash
sha256sum -c SHA256SUMS
python3 source/scripts/check_patch_evidence.py .
```

开发分支先以 `d5fd3b8` 给出样例，`87adae0` 实施。程序、生成源、官方客户端文件清单和隔离 Kessoku 资源摘要见逐项观测。官方 1.5.5 的 hbb_common 为 `4aa4ed26519b15ede45ca3fa5b955c687b4cd3ae`。设置 U 指向已有只读 RustDesk Server checkout，其中的旧子模块仅用于 1.4.0 对照。D 指向含固定工作区提交的只读 rustdesk/rustdesk 仓库。P 指向上述客户端提交的 protos/rendezvous.proto。脚本先验证客户端文件摘要，再分别比对生成的字段。保留已有开发盘缓存变量，使用仓库 CI 的 Rust 1.97.1、Linux 构建依赖、Python 3.11+、OpenSSL、libsodium、socat 和 iproute2。先预备离线测试依赖。不要把人工复核实例、正式数据或部署凭据带入。

在 Starry 根目录用 Bash 执行。测试命名空间内没有外部出口。Rust 测试需要非回环接口，单独挂载仅指向本地的 DNS 配置。初次空路由测试中，relay.example.test 的解析等待曾导致认证测试在监听前超时。只调整命名空间后原测试通过。生成器两次输出共 229 个文件，逐字节相同。上游 build.rs 在 Cargo 开始后更新 src/version.rs 的构建时间。源码复验须在编译前进行，跨时刻重建应保存各自的实际程序摘要。

```bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
: "${DEV_TEMP_BASE:?}" "${TMPDIR:?}" "${CARGO_TARGET_DIR:?}" "${U:?}" "${P:?}" "${D:?}"
mountpoint -q /mnt/dev-temp
test "$(git rev-parse '1.1.16-patch-v1.4.0^{commit}')" = 622e78431ed954ea1cc83174cd7132748861999d
python3 scripts/check_contracts.py
python3 scripts/check_workflows.py
python3 scripts/check_docs.py
python3 -m unittest discover -s scripts -p test_docs.py
python3 scripts/test_overlay_replay.py "$U" "$P" "$D"
W=$(mktemp -d "$DEV_TEMP_BASE/build/projects/starry141.XXXXXXXX")
chmod 700 "$W"
mkdir "$W/tag"
git archive 622e78431ed954ea1cc83174cd7132748861999d | tar xf - -C "$W/tag"
for group in old new; do
  T="$W/$group"
  mkdir -p "$T/libs/hbb_common" "$W/$group-bin"
  git -C "$U" archive 73523b31cfd25d77dee862e6fc9f5e1fb5e485ef | tar xf - -C "$T"
  if [ "$group" = old ]; then
    src="$W/tag"
    git -C "$U/libs/hbb_common" archive 83419b6549636ee39dacef7776c473f5802e08d6 | tar xf - -C "$T/libs/hbb_common"
  else
    src=$PWD
    pin=4b066b1fbaa8d5d6f9b53cb1e5b25e484f229da1
    git -C "$D" archive "$pin:libs/hbb_common" | tar xf - -C "$T/libs/hbb_common"
    git -C "$D" show "$pin:LICENCE" > "$T/libs/hbb_common/LICENCE"
  fi
  python3 "$src/scripts/apply_overlay.py" "$T"
  (cd "$T" && cargo build --locked --release --bins -j 4)
  cp "$CARGO_TARGET_DIR"/release/{hbbs,hbbr,rustdesk-utils,starry-control-agent} "$W/$group-bin/"
  sha256sum "$W/$group-bin/"*
done
B="$W/new-bin"
H="$W/old-bin/hbbr"
python3 scripts/test_identity.py "$B/rustdesk-utils"
printf 'nameserver 127.0.0.1\noptions attempts:1 timeout:1\n' > "$W/resolv.local"

starry_test_net() {
  sudo unshare -mn -- bash -ec '
    mount --make-rprivate /
    mount --bind "$1" /etc/resolv.conf
    ip link set lo up
    for n in 33 34 35; do ip addr add 192.0.2.$n/32 dev lo; done
    if [ "$2" = rust ]; then
      ip link add qa0 type veth peer name qa1
      ip addr add 10.42.77.1/24 dev qa0
      ip link set qa1 up
      ip link set qa0 up
      ip route add default dev qa0
      ulimit -n 8192
    fi
    shift 2
    exec setpriv --reuid "$SUDO_UID" --regid "$SUDO_GID" --clear-groups -- "$@"
  ' sh "$W/resolv.local" "$1" env HOME="$HOME" PATH="$PATH" TMPDIR="$TMPDIR" \
    CARGO_TARGET_DIR="$CARGO_TARGET_DIR" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" \
    RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_NET_OFFLINE=true \
    PYTHONDONTWRITEBYTECODE=1 "${@:2}"
}
(cd "$T" && starry_test_net rust cargo test --locked --lib --tests -j 4 --no-fail-fast)
(cd "$T" && starry_test_net rust cargo test --locked --test websocket_signal -- \
  --ignored --skip two_relay_observation --test-threads=1)
(cd "$T" && cargo test --locked --test websocket_signal --no-run --message-format=json) > "$W/artifacts"
ws=$(python3 -c 'import json,sys;print(next(t["executable"] for t in map(json.loads,sys.stdin) if t.get("executable") and t["target"]["name"]=="websocket_signal"))' < "$W/artifacts")
starry_test_net wire python3 scripts/test_native_punch.py "$B/hbbs"
starry_test_net wire python3 scripts/test_two_relays.py "$B" "$ws" "$W/two"
for old in hbbs hbbr; do
  mkdir "$W/mix-$old"
  for name in hbbs hbbr; do
    bin="$B/$name"
    if [ "$old" = "$name" ]; then bin="$W/old-bin/$name"; fi
    ln -s "$bin" "$W/mix-$old/$name"
  done
  starry_test_net wire env STARRY_TEST_LEGACY_TELEMETRY=1 python3 scripts/test_two_relays.py \
    "$W/mix-$old" "$ws" "$W/two-old-$old"
done
starry_fleet_case() {
  starry_test_net wire python3 scripts/test_fleet_node.py "$@"
}
starry_fleet_case "$H" --closing --supervised --baseline
for flag in bad-ack revoked conflict offline stale crash legacy busy; do
  starry_fleet_case "$B/hbbr" --closing --supervised "--$flag"
done
for flag in closing recovery accounting operations; do
  starry_fleet_case "$B/hbbr" "--$flag"
done
starry_fleet_case "$B/hbbr" --binding
for flag in light reply-address reply-features management; do
  starry_fleet_case "$B/hbbr" --binding "--$flag"
done
starry_fleet_case "$B/hbbr" --binding --management --stopped-rebuild --final
starry_fleet_case "$B/hbbr" --binding --management --persist-failure --final
starry_fleet_case "$B/hbbr" --binding --operations --final
starry_fleet_case "$B/hbbr" --binding --operations --final --switch "$H"
for binary in "$H" "$B/hbbr"; do
  starry_test_net wire python3 scripts/measure_fleet_idle.py "$binary" 65
done
```

two 系列输出含测试凭据和原始状态，仅可保存在专用私有目录。提取脱敏结果后清除自建测试环境。测试使用的本地 HTTPS 夹具核验签名，模拟接收及幂等确认，不能代替 Kessoku 的接收器。

## S01 原始探测与官方桌面

在两次独立启动的测试中心中分别装入旧、新 HBBS。TEST_CENTER_PID 取自当前自建中心容器，BRIDGE_IP 为该容器自己的桥接 IPv4，S6 指向只读 S6 源码。先核实容器归属和地址。该地址的本机路由可以是 local dev lo，禁止传入 127.0.0.1。旧端应返回 1，新端应返回 0。

```bash
test -n "$TEST_CENTER_PID" && test "$TEST_CENTER_PID" -gt 1
sudo nsenter -t "$TEST_CENTER_PID" -n -- ip route get "$BRIDGE_IP"
sudo nsenter -t "$TEST_CENTER_PID" -n -- /usr/bin/python3 -B - "$BRIDGE_IP" \
  < "$S6/tests/integration/nat-interop.py"
```

| 检查 | 旧端或对照 | 同组候选 |
| --- | --- | --- |
| 原始 NAT | TCP 通过，UDP 1.5 秒超时 | 两种回映均与源端口一致 |
| 线协议 | 旧字段缺失、端口 0、单端、超界和无探测 | 禁用、强制、错误许可、错代、重复、过期、更换映射及重新探测均有断言 |
| Rust | 初次运行的命名空间问题已保留 | 常规 181 通过，另跑 1000 WS、WebRTC 寿命与重启、双中继三项均通过 |
| 受管退出 | 基线监管退出没有末次待确认 | 21 种夹具场景通过，含 360536 字节双计数重试 |
| 静态与控制 | 旧 HBBS 或旧 HBBR 均无静态累计 | 两个真实 HBBR 排空、恢复、WSS 断开、下线及重启换期通过 |

### 桌面复测方法

1. 只用未改动的官方 Linux 1.5.5。为 A、B 各建独立私网和一对一出口，中心看到两个不同源地址。允许双向对端 UDP。只对 A、B 间的 TCP 做路径对照，保持到中心与 HBBR 的连接。关闭两端 WebSocket、WebRTC，开启 UDP 打洞，清空强制和自定义中继偏好。C、D 为关闭传统 UDP 打洞的对照。G、H、J 为启用 WebSocket 和 WebRTC 的受信 WSS 端，使用隔离 STUN。
2. 双向拨号，被控桌面显示红色标记，主控看到首帧后点击文本区、输入当次随机挑战，被控端确认完全匹配才变绿，主控再确认绿色画面。读取官方主控日志的最终建立行，双方同时用 `ss -un` 采样并核对端口互为对端，另取对端流量和 HBBR 配对及转发差量。仅输出端口与汇总。自动选择不限制对端路径时实际选 TCP。阻断传统探测及对端 UDP 后 TCP 仍有输入回显。
3. 双可信 WSS 比较放通对端路径和仅允许可信 443。再测 J→C、D→J 和显式强制。单独记录 offer、answer 和两方向 ICE。WSS 可用直连组两侧分别观察到 1 次邀约、1 次应答和 4 次候选转交，最终 WebRTC，备用中继配对随即释放。限制组最终 WebSocket 中继。混合组按控制端分别为 WebSocket、原生 Relay。
4. 文件测试应给被控 Linux 一个真实登录的 seat0。最初无控制台容器失败，另一个用户态 NAT 样本选中 Relay，两者都不计为 UDP 文件。测试虚拟机接独立第三个出口，对端 TCP 关闭。以官方文件窗口分别发送 262144 字节和接收 196608 字节新随机文件，双方分别执行 `sha256sum from-guest.bin to-guest.bin`。同组 UDP 套接字为 53649 与 55412，双向摘要相等。收发共用一次官方文件会话。未用改写客户端或文件接口代替。

### S02 阶段与故障样本

结果表的键由场景与主控、被控字母组成。auto 为双候选，one 为单端，ports 为两端同步采样，nopeerudp 为禁用路径。peer 字节为稳定窗口两端发往对端的网络字节合计。hbbr_network_bytes 含后台探测，只用于佐证。paired 仅为曾经完成配对的次数。WebSocket 指主控最终使用 WSS 中继。

在自有测试机的网络命名空间按被控 UDP 登记源端口模拟回程有效期。每次向 21116 发送时刷新 4 秒窗口，只有 short 组丢弃窗口外从该端口返回的数据。稳定组只计数。从心跳后立即、约 6 至 10 秒后分别发起，记录实际延时。lost 丢一次小心跳应答，reply 丢一次被控打洞回答，均验证命中次数为 1。A→B 较晚一组受先前 /r 保存的偏好影响，明确标记 saved_relay_preference。自动直连对照取 B→A 和新偏好样本。

31 次拨号中 30 次取得实际首帧及输入回显。传统 UDP 8、TCP 8、WebRTC 1、WebSocket 7、原生 Relay 6。late-ba 在 7143 ms 拨号，4 个登记回程包过期被丢，中心有 2 次 UDP 候选和 4 次 TCP 候选，后见 2 次 TCP 回答，无 UDP 回答、配对或首帧。当时对端 TCP 也被阻断。保留该失败。新心跳后立即拨号、稳定映射晚拨、丢一次应答后重试均实际走 UDP。放通 TCP 后相同短窗口晚拨两次均通过 TCP。没有发现向旧代次错误分发的证据，不改变客户端偏好、租约或旧应答时限。无真实双公网中心同时 A/B 或公网 ICE 归因。

## S05、S03、S04 与未闭合项

- 用受信 Agent 在停止唯一静态 HBBR 前、停止 16 秒后、重启 16 秒后读取 status 和 relays。HBBS、控制通道始终可用。两项静态路径均为真、假、真。中间 PATH_FAILED，路由资格清空，meter 为空。两种新旧进程交叉组合仍可路由，无虚构静态累计。
- 用本地 HTTPS 中心验证轻量、全功能、自定义。首个响应丢失、绑定地址不符、回包提权、满载、租约到期、活动中拒绝停止及重启、主动停机重建保留意图均有检查。轻量实际转发 4096 字节，混合双向收发，限速测试另传 262144 字节。公网可达与两台真实异机新增尚待验证。
- 监管正常退出读取旧工作进程累计。丢首次确认，第二次字节不符，第三次确认，夹具只接受一份。另测离线重启后强杀待确认进程、陈旧副本、403、409、旧接收方及持久化前强杀。强杀模拟进程丢失，未做真实断电或块设备故障注入。工作进程按已批准的不同 SHA-256 切为 1.4.1 → 1.4.0 → 1.4.1，核对三次实际进程与两次末次接收。每次发出排空指令前注入一帧，两个被替换进程各自的 RX、TX 均为 4098 字节。另用测试目录占用待确认文件路径，停止操作被拒并持久化 FINAL_PERSIST_FAILED，恢复后仍为同一工作进程。镜像摘要为夹具声明，未实测镜像更新工具。K03/K04 就绪后分别验证数据库提交后丢确认、同键冲突、重复序号、旧副本、分区重连、撤销、重启、跨日和计量来源互斥。
- 65 秒单进程直接模式，基线与候选各 3、4 次上报，进程 write_bytes 各 24576、32768，平均每次 8 KiB。候选 RSS 8508 → 7896 KiB，单核占用约 0.015%。采样粒度及心跳抖动影响短测。A23 的三轮 60 分钟及 24 小时长期运行未完成。
- 本轮没有真实跨机结果。S6 的 A13、A22、A23、A26–A28 和最后 A25、Kessoku 实际持久化与展示、整组恢复演练仍待完成。暂不替换正式版本锁。回退按候选说明执行。
