# JamScript DevNode

[English](DEVNODE.md)

本地开发用单服务节点，支持 JamScript Native 标量服务和签名钱包。默认仅监听 127.0.0.1:8787。仅运行受信任的开发产物。不要给此端口配置公网代理。

## 首次运行

在 JamScript 源码根目录准备 [Jambda 和 Rust 工具链](README.md)。使用虚拟环境安装 Python 依赖，设置 JAMBDA_DIR 指向指定提交的 Jambda。首次启动编译本地执行器。首次部署需要新的数据目录。构建服务时使用独立工作目录，避免干扰其他原生构建。

```bash
python3 -m pip install -r tools/jam-native/requirements.txt
cargo build --locked -p jamscript-cli
export PATH="$PWD/target/debug:$PATH"
jams native build examples/jam-native-counter/service.ts --output .jams/dev/counter
jams dev --artifact .jams/dev/counter --data .jams/dev/db --service 1000
```

后续启动只需指定相同的 --data。用 --engine 指定已经编译好的可信执行器可以跳过每次构建。默认 cargo 目标目录下的执行器是 tools/jambda-probe/target/debug/probe。

```bash
jams dev --data .jams/dev/db --engine tools/jambda-probe/target/debug/probe
```

每个目录对应一个 SQLite 数据库，保存服务编号、代码、ABI、队列、状态和回执。启动会校验代码哈希。传入不同服务、ABI 或产物会失败。需要更换服务时使用新目录。签名钱包每次新部署使用独立签名域，不能复用线上服务或测试向量的密钥。停止节点后备份整个数据目录，包括可能存在的 WAL 文件。

## 请求示例

```bash
base=http://127.0.0.1:8787/v1
curl -fsS "$base/health"
curl -fsS "$base/service"
tx=$(curl -fsS "$base/transactions" --json '{"requestId":"demo-1","action":"increment","args":{"delta":3}}' |
  python3 -c 'import json,sys;print(json.load(sys.stdin)["id"])')
curl -fsSN "$base/transactions/$tx/events"
curl -fsS "$base/transactions/$tx"
curl -fsS "$base/query" --json '{"query":"count"}'
```

- 公共操作用 requestId 去重。网络超时后使用相同 ID 和输入重试。相同 ID 携带不同调用会返回 409。要重复增加相同的值，使用新的 ID。
- 签名操作沿用原生网关的 action、args、packet，ID 为签名包的 BLAKE2b-256。钱包查询使用 query 和 addresses。重复包读回同一回执。签名有效但业务未写入时，packet-v1 的 wroteState 为 false，仍可能消耗 nonce。
- 202 表示已排队。状态包括 queued、committed、rejected、failed。已结束的重复请求返回 200。排队上限 32，超出时返回 429。VM 子进程超时或失败时不提交状态。
- 高度仅在本地提交后递增。confirmation 为 local，finalized 恒为 false。无状态变化的标量操作按拒绝处理，不能从这一结果区分溢出和合法空操作。

## 恢复和限制

单写者按队列顺序处理。每笔调用以独立 Rust 子进程载入应用存储快照，执行 Jambda Refine 和 Accumulate。SQLite 在一个事务中更新存储、回执和高度。进程意外退出后，未提交的队列项会根据上一次提交的状态重新计算。只有数据库拥有提交权。重启不依赖原产物目录。

MVP 采用 Python HTTP 服务和 Rust 执行器，每笔复制完整应用存储，只适合小型开发数据。未持久化 JAM 共识、跨服务消息、完整服务账户或执行缓存。协议和计费限制见 [兼容范围](README.md)。Locus 需要识别本地回执后再切换网络。

## 端到端验收

使用 [历史钱包测试产物](README.md) 和 pqc_fixture。测试只操作临时数据目录，强制终止的进程仅为测试自行启动的实例。

```bash
tools/jambda-probe/run.sh --build-only
python3 -B tools/jambda-probe/e2e.py target/debug/jams tools/jambda-probe/target/debug/probe .jams/dev/counter "$out/dual/tools/jam-native/dist"
```

## 2026-12-13 上海时间验收

基于 JamScript 1930be4、Jambda 1cc1e841fcdb6eda2a329978cbee943ab07dac6b 和 nightly-2026-05-02。两个服务均为临时离线部署，无公网监听。

| 验收 | 实测结果 |
|---|---|
| Counter 1000 | 3 后排队加 5，强制终止，重启后 8。溢出保持 8，再排队 24 次加 3，高度 26，读回 80 |
| 部署隔离 | 相同目录切换钱包被拒绝，再次启动仍为高度 26 |
| 双算法钱包 2267258899 | 公钥被替换返回 HTTP 400，金额被篡改返回 rejected。转账重放返回原始回执。重启后高度 3，余额 75 和 25，nonce 2 和 1 |
| 数据库故障注入 | 模拟回执写入失败，存储、队列和高度回滚，解除故障后可提交 |
| 原生回归 | 20 项单测通过。两版 Counter 和钱包直接执行结果与上一阶段日志相同 |

故障注入测试使用模拟的执行结果和真实 SQLite 事务，运行方式为 `python3 -B -m unittest discover tools/jambda-probe`。
