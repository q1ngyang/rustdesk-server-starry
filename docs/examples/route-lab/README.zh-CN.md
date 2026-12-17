# 本机 GEO 调度与配对夹具

[English](README.md) | **简体中文**

夹具源码在 [`overlay/tests/route_lab/`](../../../overlay/tests/route_lab)，生成后位于 `tests/route_lab/`。

用三个独立 HBBR、一个 HBBS、四个 TLS 入口验证实际选路和双向收发。夹具通过 Starry 已有的 `hbb_common` 使用桌面端线格式。每轮生成临时设备身份，验证服务器签名的被控公钥，再连接 HBBS 下发的 HBBR。它不登录远程桌面，不能用来认定官方客户端直连或换网成功。

## 在开发盘运行

使用已经应用本轮补丁的全新临时生成树。下面命令从这个生成树根目录执行，只把测试 CLI 复制到这份一次性构建副本。发布构建另外使用干净生成树。环境需设置开发盘上的 `TMPDIR` 和 `CARGO_TARGET_DIR`，Linux 上需有 Python 3、OpenSSL、socat、iproute2、util-linux 和可用的用户命名空间。

```sh
set -eu
test ! -e src/bin/starry-route-lab.rs
cp tests/route_lab/starry-route-lab.rs src/bin/
cargo build --locked --offline --bin hbbs --bin hbbr --bin starry-route-lab
lab_dir="$(mktemp -d "$TMPDIR/starry-route-lab.XXXXXXXX")"
cp "$CARGO_TARGET_DIR/debug/hbbs" "$CARGO_TARGET_DIR/debug/hbbr" \
   "$CARGO_TARGET_DIR/debug/starry-route-lab" "$lab_dir/"
unshare --user --map-root-user --net -- \
   python3 -B tests/route_lab/run.py "$lab_dir" > "$lab_dir/results.jsonl"
```

运行器要求新的仅有 `lo` 的网络命名空间。它在 `TMPDIR` 建立独立工作目录，生成临时 CA 与服务证书，使用静态 v4 池、`secure_tcp.mode=auto` 和合成地区库。运行结束会停止本轮子进程并清理临时身份。静态实验不连接 Kessoku，不依赖真实公网地址。受管池需在单独的联调环境复验。

| 输入 | 合成记录 | 预期原生地址 |
| --- | --- | --- |
| 192.0.2.10、.11、.12 | JP | 192.0.2.31:36117 |
| 198.51.100.10、.11、.12 | SG | 192.0.2.32:36217 |
| 203.0.113.10、.11、.12 等其余地址 | 未知 | 192.0.2.33:36317 |

每组用 .10 发起，.11 被控，覆盖 `native`、`wss`、`mixed`（发起端原生）和 `mixed-reverse`（发起端 WSS）。12 条 JSONL 均需退出码为 0，分配地址匹配，签名验证成功，双向各收到 65,537 字节并逐段比对一致。一个 Mixed 样本还将总量分摊到两秒内持续收发。原生双端使用 TCP 原始数据流，混合配对中的原生腿沿用 RustDesk 分帧。

## 复用单次配对

仅使用隔离实验实例和临时公钥。为独立实验准备合成库可用 `python3 -B tests/route_lab/country_fixture.py "$lab_dir/fixture.mmdb"`，输出文件必须不存在。在 HBBS 的实验工作目录按配置挂载为 `mmdb/GeoLite2-Country.mmdb`。服务器加载的是本地测试文件，不要把该文件发布或用于生产定位。

```sh
"$lab_dir/starry-route-lab" --secure-tcp \
  --hbbs 192.0.2.30:35116 --key-file "$lab_dir/id_ed25519.pub" \
  --source 192.0.2.10 --target 192.0.2.11 --mode mixed \
  --id-url wss://id.lab.invalid:35443/ws/id --ca "$lab_dir/ca.pem" \
  --resolve id.lab.invalid=192.0.2.30 --resolve jp.lab.invalid=192.0.2.31 \
  --relay-wss '192.0.2.31:36117=wss://jp.lab.invalid:36120/ws/relay' \
  --expect 192.0.2.31:36117 --bytes 65537 --hold 2
```

- `--secure-tcp` 用于 HBBS 的 auto 模式。原生信令会校验签名并完成密钥交换。服务端为 off 时省略该参数。WSS 使用系统信任库或 `--ca` 指定的 PEM，保留域名核验。
- `--resolve` 和 `--relay-wss` 可重复。实际连接目标限制为本地、私网及文档 IPv4 地址。默认两端真实绑定传入的源地址，需提前在实验空间分配。仅在没有外部流量的测试 TLS 转发器后可加 `--forwarded`，让 WSS 连接通过 `X-Real-IP` 表达这些合成地址。生产代理应自行覆盖转发头。可用 `--origin` 核对已允许的浏览器来源在静态池中的行为。
- `--expect` 为 HBBS 下发的原生地址。省略时只报告选中地址。`--expect none` 仅接受明确无可用节点的信令结果，连接超时或注册失败都算失败。
- `--bytes` 表示每个方向的总应用字节，`--hold` 单位秒。输出依次是 `offered`、`paired` 和 `complete`。仅在 `complete` 后记录成功。输出的 `expected_hbbr_rx` 和 `expected_hbbr_tx` 是基于已校验载荷的预期值。在独占的受管节点上另查同一进程稳定采样前后的实际差值，避免把推算值当作遥测读数。
