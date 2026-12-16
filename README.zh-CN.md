<div align="center">

# JamScript

**以接近 TypeScript 的开发体验构建 JAM 服务。**

[English](README.md) · [简体中文](README.zh-CN.md) · [文档](https://docs.minijam.xyz/zh-CN/docs/jamscript)

![Release](https://img.shields.io/github/v/release/ArcheLabs/JamScript?include_prereleases&sort=semver)
![License](https://img.shields.io/github/license/ArcheLabs/JamScript)

</div>

JamScript 提供构建 JAM 服务所需的语言、编译器、CLI 和客户端 SDK。
源码包含基于 Jambda 的单机开发流程，由 Jambda 执行
编译后的 PVM 服务的 Refine 和 Accumulate 入口。
[Locus 预览站](https://locus-preview.minijam.xyz/)通过 DevNode 运行钱包、
转账、水龙头和流动性池。

## 开发方式

| 方式 | 适用场景 | 确认方式 |
| --- | --- | --- |
| [Jambda DevNode](tools/jambda-probe/DEVNODE.md) | 用 `jams dev` 在本机运行单个原生服务，将状态、调用队列和回执保存在 SQLite 中 | 本地提交 |
| [已发布的 MiniJAM 流程](https://docs.minijam.xyz/zh-CN/docs/jamscript) | 使用发行版 CLI、托管编译器和 Backend，接入配置好的 MiniJAM 网络 | 取决于所配置的网络 |

## 通过官方安装器运行 DevNode

在 Ubuntu 24.04 x86-64（glibc 2.39 或更新版本）上，支持 DevNode 的发行版
会随 CLI 安装独立运行时和预编译计数器。安装后直接启动：

```bash
curl -fsSL https://install.minijam.xyz/jamscript | bash
export PATH="$HOME/.local/bin:$PATH"
jams dev --demo
```

首次启动会下载锁定的执行器并校验 SHA-256。要运行自己的原生服务，
请通过 `jams dev --artifact /path/to/artifact --data /path/to/data` 提供编译产物。

## 启动 DevNode

使用 Linux x86-64 和 JamScript 源码。按
[构建指南](tools/jambda-probe/README.md)安装 Python、含 `rust-src` 的
Rust nightly 及 `cargo-jam-build`。在 Linux x86-64（glibc 2.34 或更新版本）
上，本机没有执行器时，`jams dev` 会自动下载锁定版本并校验 SHA-256。

以下命令从 JamScript 根目录运行。

```bash
python3 -m venv .venv
source .venv/bin/activate
python3 -m pip install -r tools/jam-native/requirements.txt
cargo build --locked -p jamscript-cli
export PATH="$PWD/target/debug:$PATH"

jams native build examples/jam-native-counter/service.ts --output .jams/dev/counter
jams dev --artifact .jams/dev/counter --data .jams/dev/db --service 1000
```

另开一个终端，提交一次加法调用，等待回执并读取计数。

```bash
base=http://127.0.0.1:8787/v1
curl -fsS "$base/health"
tx=$(curl -fsS "$base/transactions" \
  --json '{"requestId":"readme-demo-1","action":"increment","args":{"delta":3}}' |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["id"])')
curl -fsSN "$base/transactions/$tx/events"
curl -fsS "$base/query" --json '{"query":"count"}'
```

使用 `jams dev --data .jams/dev/db` 重启时会沿用原数据库。API 默认监听
回环地址。请运行可信产物，并保持 DevNode API 仅在本机可访问。
回执使用 `confirmation: "local"` 和 `finalized: false`。

原生客户端 SDK 支持 Ed25519 和 ML-DSA-65 签名。在服务中显式启用浏览器钱包后，
也可使用 EVM 和 Polkadot 钱包证明，以及 Solana 的 Ed25519 签名。
参阅 [DevNode API 与恢复](tools/jambda-probe/DEVNODE.md)、
[原生编译器与 ABI](tools/jam-native/README.md)和
[Locus 接入](https://github.com/ArcheLabs/locus)。

## 已发布的 MiniJAM 版本

在发行版支持的平台上安装 CLI、托管编译器和 Backend，目前支持 Linux x86-64
与 macOS Apple Silicon。

```bash
curl -fsSL https://install.minijam.xyz/jamscript | bash
```

如需指定发行版本，可在 `bash` 后追加 `-s -- --version <tag>`。
上面的 DevNode 流程从源码构建。已有 MiniJAM 项目并配置好本地网络时，
可使用发行版流程。

```bash
jams build
jams deploy --network local
jams backend start --network local
```

## 开发状态

JamScript 和原生编译器仍处于开发者预览阶段。DevNode 单机运行一个服务，
本地 Gas 数据用于诊断。验证最终确认需要使用开发网络。
通用 JAM 主网部署仍是后续工作。

## 许可证

[Apache-2.0](LICENSE)
