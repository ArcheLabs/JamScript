# JamScript 原生服务在 Jambda 上的单机验收

[English](README.md)

参见 [DevNode 启动、RPC 和重启验收](DEVNODE.md)。

本工具用 Jambda TinySpec 和解释器执行 JamScript 的原生 JAM 产物。它只运行受信任的测试文件。无需 MiniJAM、节点 RPC、验证者或线上密钥。

## 手动安装预编译执行器

本机没有执行器时，`jams dev` 会自动下载并校验。若要离线安装，可预先下载 Linux x86-64（glibc 2.34 或更高版本）的压缩包和 `SHA256SUMS`。
运行 `sha256sum -c SHA256SUMS` 后解压。每次启动 `jams dev` 时用
`--engine` 指向解压后的 `probe`。Locus 部署可通过 `ENGINE` 指定同一个文件。
[DevNode 预编译执行器 0.1.0](https://github.com/ArcheLabs/JamScript/releases/tag/devnode-probe-0.1.0)

## 从源码复现

准备 Python 3.11+、cryptography 40+、Rust nightly-2026-05-02（含 rust-src）、cargo-jam-build 0.2.0 和有读取权限的 Jambda 仓库。以下命令从 JamScript 根目录运行。构建脚本会生成 tools/jam-native/src/program.rs，建议在干净的开发副本中运行。

```bash
set -euo pipefail
export RUSTUP_TOOLCHAIN=nightly-2026-05-02
out=$(mktemp -d)
export JAMBDA_DIR="$out/jambda"
git clone git@github.com:ArcheLabs/jambda.git "$JAMBDA_DIR"
git -C "$JAMBDA_DIR" checkout --detach 1cc1e841fcdb6eda2a329978cbee943ab07dac6b
JAM_NATIVE_OUT="$out/counter" scripts/build-jam-native.sh examples/jam-native-counter/service.ts
tools/jambda-probe/run.sh "$out/counter/jam-native-service.jam"
```

钱包测试使用 历史 dual-v1 服务。需要原始 79784 字节文件及对应 native.abi.json。请保留这两份文件的配对关系。下方命令使用公开测试签名域和测试密钥，仅供离线验证。禁止在新网络沿用测试身份。

```bash
cargo build --locked --manifest-path tools/jam-native/Cargo.toml --features dual --example pqc_fixture
mkdir "$out/old" "$out/dual"
git archive b597c2368b555e76a53663a33e504b830320b63f | tar -x -C "$out/old"
git archive f791bcd70baeb3bce4ce7d8f1992282f657f87ac | tar -x -C "$out/dual"
(cd "$out/old" && scripts/build-jam-native.sh)
(cd "$out/dual" && JAM_SIGNING_DOMAIN=726fe1750b245f1ddc0f8b7d8a3d99fd6c6f4519c3a013aae3ee2bbbf8b563ea JAM_WALLET_PROFILE=dual-v1 scripts/build-jam-native.sh examples/jam-native-wallet/service.ts)
tools/jambda-probe/run.sh "$out/old/tools/jam-native/dist/jam-native-counter.jam" "$out/dual/tools/jam-native/dist"
```

## 验证范围

每个文件创建独立的 MemDb，预置服务信息、代码原像和查询记录。每轮推进本地 slot，构造单条 WorkItem。run_one_refine_item 执行真实 PVM，工作包使用空授权轨迹，normalize_item_outputs 和 assemble_work_report 生成报告，服务内的钱包验签照常执行。原始 WorkReport 直接传给 progress_accumulate。测试读取内存 overlay 中的存储键，逐步检查输出。

- Counter 逐笔检查 Refine 输出、加法、溢出后状态不变和继续写入。
- dual-v1 复用 wallet_smoke.py 的六个用例，核对验签输出、余额、变更次数和 nonce。重放包可通过验签，Accumulate 应阻止重复扣款。
- 日志的 refineGas 是该工作项完整 Refine 成本。历史钱包报告仅统计认证区间，两者口径不同。

测试使用合成锚点和直接安装服务。它没有执行 Bootstrap 部署、完整区块导入、共识、持久化或崩溃恢复。工作报告成功不代表业务写入成功。此工具不生成网络 finalized 回执。

## 兼容范围

未适配时两份历史服务在首次 Refine 调用失败。跟踪显示 guest 请求 fetch(2)，原宿主将 2 解释为 lookup。修正调用编号后又在 JamV1 的 unlikely 指令处触发预解码错误。此工具将适配限定在测试进程中，保留原始服务哈希和代码原像。

- JamV1 指令缓存仅在指令位图标记的位置转换。把 unlikely 提示降为 fallthrough，并将 101 至 110 的一元指令编号平移一位。指令地址和立即数保持不变。
- 按 jam-types 0.2.0 编码 Refine 的紧凑整数。TinySpec 的协议参数去掉四个额外字段，在 134 字节宿主缓冲区内提供 122 字节有效前缀及零填充。
- 仅支持 gas、grow_heap、fetch、read 和本服务 write。按绝对页数扩堆，测试上限 64 MiB。其他宿主调用会中止测试。
- 该路径未实现 JamV1 完整计费。分支提示、扩堆、宿主调用和操作计费均需进一步对照测试。不得使用本地 Gas 推算网络费用或设置生产上限。

## 2026-12-13 20:45 CST 验收记录

JamScript 基线 724cb1ac6c5de0d7adba7d4bd26c54075ace8cb2。Jambda 1cc1e841fcdb6eda2a329978cbee943ab07dac6b。依次运行当前 Counter、历史 Counter 和历史双算法钱包。历史 Counter 的 SHA-256 和钱包的 BLAKE2b-256 均与 原始验收记录相符，钱包代码哈希为 caf10fc7dfa4f0e7f8b3d6adc3f6cbebe8093adc08c065d0e5e5d3c1ba8f61b4。两轮业务输出相同。历史 Counter 溢出触发 guest trap，当前版通过检查跳过写入。两者都保持 8，且下一次加 1 成功。仅前两次计数与六次钱包操作有历史对照。

```text
service=1918696915 bytes=9887 sha256=7bdfe8f71343ef8f575414cc5265d0195b53286d99338d4e0192f165890e71f7
refineGas=2368 count=3
refineGas=2368 count=8
refineGas=2368 count=8
refineGas=2368 count=9
service=1918696915 bytes=9979 sha256=4f445f340717b749e364fec46262c11e0459433b310ab96d827b1031ff457022
refineGas=2368 count=3
refineGas=2368 count=8
refineGas=2368 count=8
refineGas=2368 count=9
service=2267258899 bytes=79784 sha256=f8c08482ce53bed67443689a933dc9f258c4d0e23e4c9b6ce64d8ba805f317d3
issue refineGas=4148148 balances=[100, None] nonces=[1, 0]
wrong signer refineGas=62347 balances=[100, None] nonces=[1, 0]
tampered amount refineGas=4146678 balances=[100, None] nonces=[1, 0]
transfer refineGas=4148047 balances=[70, 30] nonces=[2, 0]
replay refineGas=4148047 balances=[70, 30] nonces=[2, 0]
return refineGas=1133403 balances=[75, 25] nonces=[2, 1]
```
