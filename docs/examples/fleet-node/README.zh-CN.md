# 独立 HBBR 受管节点

[English](README.md) · Starry 1.1.16-patch-v1.4.0 · Kessoku 3.1.0

## 配对

先在中心为对应实例启用 Fleet，并独立授权 Agent 的 `starry.fleet.sync`。一台 HBBR 只归一个中心，使用受管池前先从静态配置移除相同地址。不要复制中心私钥、管理证书或 Docker 套接字。

在单独的 Linux 主机复制仓库中的 `examples/fleet-node/`并准备私有工作目录。将 `.env.example` 复制为 `.env`，填写同组已验证的本地镜像及 Kessoku 的 HTTPS 来源，例如 `https://api.example.com`。只能填写来源，不能附带路径或凭据。按本地授权设置 `STARRY_FLEET_ALLOW`。先准备好网络和配置，再去 Kessoku 生成一次性配对码。

- 原生 IP 或域名使用 TCP 21117。原生节点不需要公网证书。
- 同时勾选 WSS 时，用自己的 HTTPS 站点把 `/ws/relay` 原路径反代至 `127.0.0.1:21119`，保留 WebSocket 升级头并配置适当超时。原生和 WSS 都必须落到这个 HBBR。限制 21119 仅供代理访问。普通客户端和 HBBS 均须信任 WSS 证书。
- HBBR 仅向 Kessoku 发起出站 HTTPS 上报。测试 CA 可通过只读挂载的单份 PEM 文件和 `STARRY_FLEET_CA_FILE` 指定。未配置时沿用系统信任。禁止关闭证书校验。

以下 Bash 示例使用新目录，确认 `pair.code` 和 `data` 未被其他实例占用。

```bash
umask 077
mkdir -p data
read -rsp 'Fleet code ' code && printf '%s\n' "$code" > pair.code
unset code
printf '\n'
docker compose config --quiet
docker compose up -d --pull never
docker compose logs --tail 80 hbbr
```

确认身份绑定后在宿主机执行 `: > pair.code`，保留空文件供下次只读挂载。配对和允许业务是两个阶段。中心必须验证各路径的签名，并完成同步与正租期发放。403 立即关闭新会话。断网不会续租，节点至迟在最后一次获准请求发出后 90 秒停止接收新配对，已建立会话继续。遇到 `failed` 先排查具体功能、地址和授权，再显式重配。

独立二进制用同一批环境变量并直接运行 `hbbr`。指定 `STARRY_PAIR_CODE_FILE` 指向私有码文件，固定工作目录。默认身份目录是当前工作目录下的 `.starry-fleet`。可另设 `STARRY_FLEET_DIR`，要求该目录权限为 0700 或尚未创建且父目录已存在。Docker 模板把该目录保存在 `data/.starry-fleet`。内含节点私钥、计数器和操作记录，只能做私有离线备份。不能同时启动两个副本，旧备份中的计数器被拒绝时须重配。

重配前先在中心撤销旧代，确认新请求已不再落入该节点。使用同一中心、同一节点和更高代的新码，明确设置 `STARRY_FLEET_REPAIR=1` 并重建服务。节点更换密钥并重新验证。重复启动时，同代码或空文件只恢复已有身份。绑定成功后清空码文件，恢复 `STARRY_FLEET_REPAIR=0` 并重建。不要用更换服务器地址来迁移身份。

## 本机管理权限

`native` 与 `metrics` 必选。WSS 需勾选并经中心实测。可选权限在 Kessoku 选择，同时通过 `STARRY_FLEET_ALLOW` 以英文逗号分隔明确授权。能力缺失会导致检查失败。

| 权限 | 可执行范围 |
| --- | --- |
| `drain` | 排空、恢复、定时维护。维护结束后仍需中心的有效租约 |
| `limits` | 容量及总带宽、单会话带宽。远程 Mbps 每单位为 1,000,000 bit/s。仅计中继负载字节，不含 TLS、协议头和其他进程 |
| `system` | Linux 主机 CPU、内存与状态目录所在磁盘的使用率。容器中读到的范围受挂载和命名空间影响 |
| `logs` | 节点本地生成的结构化状态行，内存中最多 5 块，每块 8192 字节，最长 24 小时，单次最多 200 行。进程重启后清空。宿主日志另按时间轮转，Compose 对容器日志仅配置大小和文件数 |
| `service` | Linux 监督进程常驻，独立启动、停止或重启数据进程。有活跃会话时拒绝停止和重启。主进程退出后不能用后台启动 |
| `upgrade` | Linux 同协议 HBBR 子进程的本机批准版本。需先有 `drain`、真实排空、零活跃会话和本地版本清单 |

## 可选的受限升级

仅在需要此功能的主机配置。由管理员在独立可信渠道核对二进制来源和 SHA-256，将批准的同平台程序放入 `approved/hbbr-1.1.16-patch-v1.4.0`，在 `approved/approved.json` 写入版本到 64 位小写十六进制摘要的映射。目录和文件须归 root 或执行用户所有，禁止组或其他用户写入，程序需要执行权限。禁止把新下载的未核验文件直接加入清单。

```json
{"1.1.16-patch-v1.4.0":"<replace-with-verified-sha256>"}
```

在 `.env` 授予 `upgrade,drain` 等所需功能，后续所有 Compose 操作使用 `docker compose -f compose.yaml -f upgrades.yaml`。二进制部署把 `STARRY_FLEET_RELEASES` 设为本机清单目录绝对路径。节点仅接受版本号，通过本地清单查找，校验程序并等待其实际监听、报告版本。启动失败或版本不符时尝试恢复上一版本，保留排空。先检查失败回执和实际版本，再决定恢复分配。保留此前可运行的程序和清单条目。监督进程自身的更新由部署者完成。

### 可重放的本地测试

在 Git 仓库根目录使用已构建的 Linux HBBR、Python 3.11 或以上、OpenSSL、libsodium 和已设置的开发盘 `TMPDIR`。管理测试会向专用临时目录复制一份二进制。以下只测试 HTTPS 控制端替身和真实 HBBR，不能替代真实 Kessoku、反代 WSS 及官方客户端验收。

```bash
python3 -B scripts/test_fleet_node.py "$HBBR"
python3 -B scripts/test_fleet_node.py "$HBBR" --accounting
python3 -B scripts/test_fleet_node.py "$HBBR" --management
python3 -B scripts/test_fleet_node.py "$HBBR" --recovery
```
