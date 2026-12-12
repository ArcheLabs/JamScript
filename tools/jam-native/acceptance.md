# JamScript 原生 JAM 首次验收

2026-12-12，上海时间。使用隔离的 Jamixir 0.8.1 tiny 网络，六个验证节点。
链配置由 PolkaJam nightly-2026-12-12 生成，Bootstrap 0.2.0。
临时网络使用发行包内置开发身份，未连接 MiniJAM，未公开 RPC。
[复现命令与限制](README.md)

- 服务 ID 为 1918696915，仅在本轮临时链上有效。
- 产物 jam-native-counter.jam 为 9979 字节。
- SHA-256 为 `4f445f340717b749e364fec46262c11e0459433b310ab96d827b1031ff457022`。
- 链上 BLAKE2b-256 为 `85ce191c63ad6e5976da7f97f229b874a8f0884019cd86d396e80450c25ce5c6`。
- 创建服务、代码逐字节读回、加 3、加 5 各阶段首次观测到的 finalized slot 分别为 10224455、10224459、10224464、10224468。
- 原配置使用 Bootstrap 0.1.29。写入在 500 万与 1000 万 accumulate gas 下均报告 out_of_gas。改用另一份完整开发链配置后通过，尚未单独验证差异的根因。
- 在本机 3.5 GiB 内存环境使用容器内可选的按需内存映射。未修改宿主机内存策略。

以下记录中 submit 依次给出目标服务、锚点和工作包哈希。finalized 为读取状态的区块。最后一行为独立复查的区块、代码哈希与计数值。

```text
code 85ce191c63ad6e5976da7f97f229b874a8f0884019cd86d396e80450c25ce5c6 9979
finalized {'header_hash': 'LjqjDVCSeP1lH9CnzVkF/oS7yVqGjCtxfcBqC1E4Jso=', 'slot': 10224451}
submit 0 {'header_hash': 'qJXP46AIoNr/h+JtNfy3mkc1Z2cig2MpIRN6p5LAe9Q=', 'slot': 10224453} f88c8f8d64f6d741b2a45d0b73fbf026e713c2c407d65d2e8a0a04ab4356dc1d
finalized {'header_hash': '7ekdo5AsIh/L5DID4cfpqHZzDGHRTwlP6PwHcpvvb08=', 'slot': 10224455}
service 1918696915
finalized {'header_hash': '9FxgWugnTNUDmJryab/t8dUqfaL0QhjGG1irDd+7iVY=', 'slot': 10224459}
submit 1918696915 {'header_hash': 'kPWa6OHN243IT6CTEjNq7wg+N8czXbgKuaQ3JI1Also=', 'slot': 10224461} 613b840109daca7cfef1930abecc087b0f5119d42cbac74943aecefb42a847e8
finalized {'header_hash': 'JwUiYsz/9ZbiHjbHsf/qUNXeS0X3e2rfH0Mfws4Uzoc=', 'slot': 10224464}
counter 3
submit 1918696915 {'header_hash': 'pCYJ1RQ0RHQkP++Q4kPme5Eo7LeQUimCmKYyxNX3/jg=', 'slot': 10224466} 2ed3a83a0b2a6db447370c108a98ddf3984d209b6680b2eaae6c7b6d73a06986
finalized {'header_hash': 'R1/P8zi3O8+UQdW1gNLhKPWU4ezYm8CAA4HH+rkUF7E=', 'slot': 10224468}
counter 8
{'header_hash': 'P9SqAiFn5BrDqTvVGtA3ml9oUI4UEGbH7Aakr+QFJD0=', 'slot': 10224472} 85ce191c63ad6e5976da7f97f229b874a8f0884019cd86d396e80450c25ce5c6 8
```

## 第二阶段 · 多操作库存服务

2026-12-12，上海时间。使用新的隔离网络，六个 Jamixir 0.8.1 验证节点和相同的 Bootstrap 0.2.0 配置。
服务 ID 为 3593800038。产物 jam-native-service.jam 共 10250 字节。
SHA-256 为 `e7d9ce5bee34c1d4fb0b4f3aecae45b289b803483dcff923f250ee3662a8a6d1`。
根据最终代码再次构建并与已部署文件逐字节比对，通过。链上代码哈希、代码原文与最终两个状态均已独立复查。

| 操作 | 已最终确认的服务累积 slot | 库存 | 销量 |
|---|---:|---:|---:|
| 进货 3 × 4 | 10224536 | 12 | 尚未写入 |
| 卖出 5 | 10224545 | 7 | 5 |
| 尝试卖出 8 | 10224550 | 7 | 5 |
| 卖出 2 | 10224557 | 5 | 7 |

超额销售时先计算销量再计算库存。减法下溢使本次操作的两项写入均未提交。服务累积 slot 推进且状态保持不变，当前未生成应用层拒绝回执。
链上测试使用独立编码的工作包。随后加入的 ABI 读取器在本地核对了同样的输入字节和错误示例拒绝路径。

```text
code e9a71c862c09e26e1e97797a41efb4358c9c2e9a736abcae9dedee2ada40e59f 10250
finalized {'header_hash': '6NjRXBZz5DR4nyvOl0/nd+qE168wTI0jVK7xD+dtZuM=', 'slot': 10224515}
submit 0 {'header_hash': 'QdIZ+ONpi47TrKzhurEfHiSn/K87zzJa08wt4FrnX+A=', 'slot': 10224517} 561a25294daf27434660b486c5405bd718171cbb211f6528aa9ddc17adce31e4
finalized {'header_hash': '1nCxLSU1BXIBZH46PcvQtysX5bqlxklFS9PDfk5oEis=', 'slot': 10224523}
service 3593800038
finalized {'header_hash': '1nCxLSU1BXIBZH46PcvQtysX5bqlxklFS9PDfk5oEis=', 'slot': 10224523}
finalized {'header_hash': 'k9FCR0LwYhP2vm26qEzNRL5hlClCuVdsnFMCE+JLXpo=', 'slot': 10224528}
submit 3593800038 {'header_hash': 'QqK3bMMSMlWrwgeulJaB0SvCI2VtqokrukFtIhcOXv0=', 'slot': 10224530} d48b89776a47f36dcc97659db7864b5204037cd3cf8c4b323cf920ab864e5f72
finalized {'header_hash': 'qDsnfkI/xhSj9lLmz00Cc04oO8eFZFwrSXxt12F7KQg=', 'slot': 10224536}
receive (3, 4) accumulated 10224536 (12, None)
submit 3593800038 {'header_hash': 'sVF67kzcXpB0kHYoe8s7xH1obYlLiBN+gkyHDCV/J+g=', 'slot': 10224539} 016233e6a1c1160d4e43fd762ef5fb217c167c475b5d65e59b23996473bf7e18
finalized {'header_hash': '2JaEEck7C+eSQMK8b5VrMBq7c67QxgByeYR7ZmE9lcM=', 'slot': 10224545}
sell (5,) accumulated 10224545 (7, 5)
submit 3593800038 {'header_hash': 'z5FsoPFqMETbZKgTrQd3wjv9U+1Ym+Pr6dnS181L9tw=', 'slot': 10224547} ae6b910dd5308d406e5cb933bf381fe4a741b3408abf8542ce62f98e2d718f79
finalized {'header_hash': 'aZt3FGwnzNFxVkUc93Rr8t+3UxRl4SKO3y0zGkhdOKk=', 'slot': 10224550}
sell (8,) accumulated 10224550 (7, 5)
submit 3593800038 {'header_hash': '5O8d3FrzizcxINo3Lad0hYC7347Et7vDwWyhdFZFrqM=', 'slot': 10224552} 96605e79031c91905578c081c2f3241859987def65577a7f86863447c13349bf
finalized {'header_hash': 'jcqcGdpjABxH5OvYGfwDRQKO+PK2YXCfp4WlA/FYuCs=', 'slot': 10224557}
sell (2,) accumulated 10224557 (5, 7)
{'header_hash': 'zDfrRdz3ndXdwH3owtXkhMS2Ys0WbDuam1mMqXCtIVg=', 'slot': 10224559} e9a71c862c09e26e1e97797a41efb4358c9c2e9a736abcae9dedee2ada40e59f
b'stock/v1' 5
b'sales/v1' 7
```

## 第二阶段续 · 条件分支和布尔状态

2026-12-12，上海时间。使用隔离的 Jamixir 0.8.1 六节点临时网络。
限额服务 3731608179 使用标量 ABI v2，代码大小为 9972 字节。
SHA-256 为 `f9ecc397b6757988f5abc74be694167d4a5449ba8cef90a5579cddb05882702e`。
复查时核对了 finalized 服务代码哈希、完整代码和两个存储键。重新构建的文件与部署产物逐字节一致。

| 开关 | 请求额度 | 已用 | 最近一次拒绝 | 已最终确认的累积 slot |
|---|---:|---:|---|---:|
| 开 | 6 | 6 | 否 | 10224623 |
| 关 | 1 | 6 | 是 | 10224630 |
| 开 | 5 | 6 | 是 | 10224634 |
| 开 | 4 | 10 | 否 | 10224640 |

开关是测试输入，不代表身份授权。拒绝标记是示例业务状态，不提供通用拒绝回执。
本轮 Counter、Inventory 重新构建并校验编码，只有限额服务部署到本轮临时链。

```text
code 26241599f84813afcd0dce3e25530d57d1d591cf1b17777f8c7c30675dc06f70 9972
finalized {'header_hash': 'hm1iNGXt1g5F1ONPDW5i0w87Wk78FNqNPeiPhS9cKbM=', 'slot': 10224604}
submit 0 {'header_hash': 'y27FwVJewsqgOYanggmFjNaxCewyzIeWIblwdC/sx5U=', 'slot': 10224607} b8541fd5931ac028ba9340715bd28e1d9fd57847879acd1a7be09b3fa02590f1
finalized {'header_hash': 'DjraDfDkZIOZi0n0SiXnE9GipVo8tmSX3f1XHmJy5xk=', 'slot': 10224609}
service 3731608179
finalized {'header_hash': 'DjraDfDkZIOZi0n0SiXnE9GipVo8tmSX3f1XHmJy5xk=', 'slot': 10224609}
finalized {'header_hash': '0raVbsWa2JFu82i9s92YX6dDfl0Tzf1wKpbVrnrZaGQ=', 'slot': 10224619}
submit 3731608179 {'header_hash': 'xu6gngkRf3Vq2oVMPsqZozbB1uJUKoiBIcjIibAny4U=', 'slot': 10224621} 86bedf19b2c17de5e5d782830eaa149101bc0c72efcc55665aba35d096d4aebf
finalized {'header_hash': '6Cps+ia5UUFwT0sjyDrePwcDtcynfSh4YmJe9Wo4LoA=', 'slot': 10224623}
reserve {'enabled': True, 'amount': 6} accumulated 10224623 (6, 0)
submit 3731608179 {'header_hash': '2Sau8RP138kEgZfyBDSX7pK2TC35zLmDyBa7pLMNxsQ=', 'slot': 10224624} b45bc58762d5c1472795224f696b46f9d1eb0d6f2167dacab0bad9676bdbf85c
finalized {'header_hash': 'hZfgzq8uZl9ZvL++XFzZuit4sMvqmg8Nnk6sWRyjqec=', 'slot': 10224630}
reserve {'enabled': False, 'amount': 1} accumulated 10224630 (6, 1)
submit 3731608179 {'header_hash': 'czWpg5b+94Q5PvhDP0x8t/F6dgg7Q5rz+CqZWD1a9tA=', 'slot': 10224632} d9f9e23cb6995b440c93710bdefa2f8cd506586d9bfbfe749c878befc306f72e
finalized {'header_hash': 'cOgYGMcw8B3SIYMRidqt12ZZoY6KeFZBKqQiWL21jEk=', 'slot': 10224634}
reserve {'enabled': True, 'amount': 5} accumulated 10224634 (6, 1)
submit 3731608179 {'header_hash': 'OxuMsXb3hlg8U+1Oj+kK6Cqy5/EI1DmsEZbJbqOVkl0=', 'slot': 10224636} 9245e4924b9e73a27614f19ba8ec4ebb30c994488671ace5f7eabc917fae1734
finalized {'header_hash': 'XhoOrXmhCYSR/54ZkUokkRCqWEWYS1OF2NoLmVKQADg=', 'slot': 10224640}
reserve {'enabled': True, 'amount': 4} accumulated 10224640 (10, 0)
{'header_hash': '1+15CFgZr3uJQCsmJMQa3GslaD/ywV28r3g6Div08c0=', 'slot': 10224643} 26241599f84813afcd0dce3e25530d57d1d591cf1b17777f8c7c30675dc06f70
b'used/v1' 10
b'denied/v1' 0
```

## 2026-12-12 上海时间 · 地址与账户记录

使用 Jamixir 0.8.1 六节点隔离 tiny 网络和 Bootstrap 0.2.0。
按 README 的 accounts 流程执行。临时服务 3341850115 在 slot 10224827
确认创建，10224831 确认代码。重建产物与最终区块读回的代码原像一致，
共 12611 字节，BLAKE2b-256 为
`175bc4bcc39c30539b8a56ef77619d7a038dbd83cf19edc951177afe94dc4760`。

| 操作 | 累积 slot | A / B 余额 | A / B 变更次数 |
| --- | --- | --- | --- |
| A 发行 100 | 10224837 | 100 / 未创建 | 1 / 未创建 |
| A 向 B 转 30 | 10224892 | 70 / 30 | 2 / 1 |
| B 向 A 转 31，余额不足 | 10224898 | 70 / 30 | 2 / 1 |
| A 向自己转 10 | 10224904 | 70 / 30 | 2 / 1 |
| B 向 A 转 5 | 10224909 | 75 / 25 | 3 / 2 |

首个转账工作包 9cc5c5ca96c2b775748322ef73700fd141fda11eba4356c0b3953adea79be380
超时。best 10224886 和 finalized 10224884 都报告 anchor is not in recent history，
最后累积仍为 10224837。核对余额后仅重提转账，未重复发行。测试期间将容器
CPU 配额从 1.15 调至 1.7。单写入者测试按工作包 Ready、累积推进及最终状态核对。
两次无变更操作没有独立的应用层拒绝回执。

按表格顺序记录工作包哈希和最终区块头哈希（Base64）。

```text
a9420e1875016874f17d7644147ef6e95fa06e0a62b19d2f8ec442c892b04911 MnmjQM2sYb8v0LGuZZHBhBiqFAm/io7tXC2kGUgzXEo=
6d0807878fbaa8bcccd14c4280a682b83df46d7c9f69e3c0f846623473785c9c 9qKWAvmvzdQs0TleLMUKEzMCt4qXjx+FCgBoFGHaCO4=
9ac1efcdd2031e8b7daa09c2cc0a77d3939ba1e6a8891e5f8587883f70b94630 g6f+r2rktqJwVgnuwKpVz0SjutbmV7qH3RXZzq9WjPI=
d511ef2ec7910aafd9ed32c945cbff16e0415d40478b2a27c3f0a7df59d9c3f6 8mXyfs+5xNK0TPgLwZ6nmZT+RBEi/ehex2uMS7GAkbg=
5d1858b09f66ccfd5d006120cef94260ff5696778ee68b7621d789d6a1cdaa9a /8yhP/4dwdOW91QK2yCOTOQcjpzGJfz0vAcT+K0KFSY=
```

独立 query.py 在 10224909 再次读到 75 / 25 和 3 / 2。
四个示例均重新构建并加载成功，解析器 11 项、原生目标 13 项、Python 客户端
5 项通过。该网络已关闭。示例使用公开操作，尚无签名和防重放保护。

## 2026-12-12 上海时间 · Ed25519 钱包

Jamixir 0.8.1 六节点临时网络，容器 CPU 配额 1.8。服务 3118900138
在 slot 10224945 创建，10224955 确认代码。Bootstrap 工作包为
`822fc67c4aca85b308ecaee20a1d24fe80e046725a2b5fed14d80e9b75945570`。
PVM 文件 37487 字节，BLAKE2b-256 为
`251b3e52c8ff0c8558df4a4cce198d5fca311530104543104e405f114afec57d`。
本次公开签名域为
`a510287b2064fb27cb5ce01eff25a5c814fd5dc029933526f512d527f2bc7992`。
按 README 的 wallet 命令复现，重建相同文件时指定上述域，新部署另选新域。

首次运行在代码确认后加载客户端时遇到 ImportError，进程尚未提交钱包操作。
重新加载模块后核对同一服务的代码原像和两个空账户，继续执行 check_steps。
已将钱包依赖检查移至部署前。下表的 nonce 是下一笔可用值。

| 操作 | 累积 slot | A / B 余额 | A / B nonce |
| --- | --- | --- | --- |
| A 签名发行 100 | 10224960 | 100 / 未创建 | 1 / 0 |
| B 冒签 A 的转账 | 10224964 | 100 / 未创建 | 1 / 0 |
| 签名后将 30 改为 31 | 10224968 | 100 / 未创建 | 1 / 0 |
| A 向 B 转 30 | 10224972 | 70 / 30 | 2 / 0 |
| 重放同一签名包 | 10224977 | 70 / 30 | 2 / 0 |
| B 向 A 转 5 | 10224981 | 75 / 25 | 2 / 1 |

依次列出工作包哈希和最终区块头哈希（Base64）。

```text
2952d14920c9bd14d53be05c360b7d0dabd2981aa5d27add2b1f5da8c486f3c2 GO1jVHgEwqtBcdDy2LYK6nc7XxQFloVq7c5palDB3fo=
2c3cfe8945bac58a71335d85797d21ecc7bcfb3ae8c4ff8c140f18aff0332294 5KvBh7uwP50dHu5vsVb+/kXdpqR5LW0rwDm3G0SNl0U=
f785e2eb32d392d5e8b3b5e9d31add5dc051b368c2651fb180db3173edf6f34c sRlydbr7Q7i7mjr5v2IGwha2A67h40e4rS9dgaIw2do=
d0b07796c6bb9f8187be05bd9a90c813afc7938a4d9d197ad75cdf985130f654 DST9IH1d2fpSzaVkPWhKoaQ7rMjVbZFb3z2wW0kWWEM=
68578eeb6e268f629acc25de6f20fbe16e58c15b03ac3f946dabce3e2e8a160b uKwbMhfOoBqpna+N8ZCWsNOZMmbCP2/eISZN2FzzVj8=
0016296b6e78cf7ab9b3bf1adb89a6a952f2455c86223fa72e65d19d91a482c6 FUpmNMMvWzmVQp+wWtGtRHWSU/CxDH8ELFlIbZgYukQ=
```

独立 query.py --nonces 在 10224981 复核余额与 nonce，记录变更次数为 3 / 2。
负例以工作包 Ready、累积推进和状态未变为依据，无应用层错误回执。
五个示例重新构建成功，钱包代码与 ABI 逐字节一致。临时网络已关闭。

## 2026-12-12 上海时间 · 原生 JAM 双算法钱包

在隔离的 Jamixir 0.8.1 六节点 tiny 网络上使用 Bootstrap 0.2.0，
CPU 配额 1.8。早期原型服务 114786570 在钱包操作前停止测试。
最终方案为两个算法分别派生带类型标记的地址，使用新的签名域与服务。

- 服务 2267258899 在 slot 10225158 创建，10225162 确认代码。
- Bootstrap 工作包为 `7b2424288d3ab0e769349a3f4b3d0a98bf9afef7a75b1bf8392cd6dbd8d43156`。
- 公开签名域为 `726fe1750b245f1ddc0f8b7d8a3d99fd6c6f4519c3a013aae3ee2bbbf8b563ea`。
- 代码 BLAKE2b-256 为 `caf10fc7dfa4f0e7f8b3d6adc3f6cbebe8093adc08c065d0e5e5d3c1ba8f61b4`。
- 复现使用 README 的 dual-v1 步骤。重建同一产物时指定上述域，独立新部署另选新域。
- 双算法文件 79784 字节，重新构建的 ABI 和 PVM 文件逐字节相同。
  原 Ed25519 配置按上轮签名域重建后与原先的 37487 字节文件一致。

A 使用 ML-DSA-65，B 使用 Ed25519。gas 样本仅覆盖 refine 中的认证区间，
含解析、地址派生和验签。负例不更新存储中的上一次样本，故以下不列其 gas。
payload 字节数不含工作包外层。每个方向仅一次转账，数据仅供本次测试参考。

| 操作 | 累积 slot | A / B 余额 | A / B nonce | payload 字节 | 认证 gas |
| --- | --- | --- | --- | --- | --- |
| A 发行 100 | 10225170 | 100 / 未创建 | 1 / 0 | 5318 | 20665451 |
| 修改公钥 | 10225175 | 100 / 未创建 | 1 / 0 | 5350 | — |
| 签名后修改金额 | 10225181 | 100 / 未创建 | 1 / 0 | 5350 | — |
| A 向 B 转 30 | 10225186 | 70 / 30 | 2 / 0 | 5350 | 20664080 |
| 重放同一转账 | 10225191 | 70 / 30 | 2 / 0 | 5350 | — |
| B 向 A 转 5 | 10225196 | 75 / 25 | 2 / 1 | 185 | 3933605 |

按表格顺序列出工作包哈希和最终区块头哈希（Base64）。

```text
520ef624b46b9987235b1fcabdd8c5a6d50c43404ae309272c1b25691fdb45ab xXCYFgWVkRO5CxG9d1GagLATNK88UW3xL0CHsaMEQo4=
588dfe99ec0f850b7f268fcf933195164a2e93cebb96fb106c6baa040c148135 TBc7cv3yHC2fqwdUYX9jS5Ny0zPYdouymFj9NE6fJPU=
0066b4138cd0b848e71211e463c50c4f5a4395cf6d5400c9c935129e8830495f Fnuw2diJ/DdXQciGq76HN47lSpHb/bEGJ8Q2GHo0bOI=
dd04cc495157e6f177035c69975171888b5e893736ca5468e15cb6446ae78a88 rLs4wPKSuUNSk73HBGWPQG4CfaUCBxmG44DnD+J7ufY=
6a1b41175b41f71a384f4e6a8758f070e517fdeffa1d053f1e679be8e58f5857 qRv0sOYQxstLTdiRNlRjGvthiHU859WWB6ZPMYhtr5E=
5d8aae6aced9e22a35f2db1f50de774d11d14e852ced05be49cd5ae3193eeb3a saKlRSuvDByvSKvlwDFyNMX+LTaNy70/MS/LXLU9qv4=
```

独立进程在 10225196 复核了余额、nonce、变更次数 3 / 2、最终认证 gas
及链上代码原像。负例核对工作包 Ready、累积推进和状态不变，无独立拒绝回执。
临时网络已关闭。签名测试使用公开固定种子，不适用于实际资金。

## 2026-12-12 上海时间 · jams native 与浏览器签名

在 Jamixir 0.8.1 六节点 tiny 网络、Bootstrap 0.2.0 和 Node 24.15.0 上验证。
复现步骤在 README 的 Using jams native from a checkout 章节。使用新签名域
和新开发密钥，原 MiniJAM、Locus 未启动。

- 服务 1198472941，代码 79784 字节。部署命令在确认代码原像后返回。
- 代码哈希 `0xb19e173fa912d9755fe84f7476eb2dbb2282773fdefb8018501f62058d622f19`。
- 构建域 `c34c3a6eb55256bc30f146cec6fb14ddca5fb67234d552880433e4a9bd27f5fc`。全新部署应重新随机生成。
- A 使用 ML-DSA-65，B 使用 Ed25519。C 在 Chromium 158.0.8127.0 的本地拦截 HTTPS
  测试页内生成 ML-DSA-65 密钥并签名，锁定后再次签名失败。CLI 只接收
  5318 字节签名包。未经过 Locus 页面或公网。
- 测试密钥仅供本次实验使用，运行结束后清理。

| 操作 | 确认 slot | 工作包哈希 |
| --- | --- | --- |
| 部署并确认代码 | 10225255 | 3a7140e7c6c9cd59d08c61190fda826e28ed6bb6b2814633ba4bbf43e34bea5c |
| A 发行 100 | 10225260 | 9d805cd4a89efd8367783cafc438a7971362e8c9134050685fb58bcedb759bc5 |
| A 向 B 转 30 | 10225266 | d084154c4c0cd2ca5ee431003822070a0a0ee42debeba74ad9ee66b6c070b94e |
| B 向 A 转 5 | 10225270 | b5c4d685755da7f5c3660fd5b6d713622c2746d83ee92286b2901403dfaca383 |
| C 浏览器签名发行 17 | 10225275 | 8f7fcf3c28630acba0a3f4239ed0d6369bfbfb6dd3e257022ea05a2ce6cd2689 |

在最终区块 10225275（区块头哈希 Base64 为
`Bsj5BnBPUrARIMnVabDdLpSj2rDph1TSz7XwmV3l2vE=`）同时读取三个账户，
余额为 75、25、17，下一笔 nonce 为 2、1、1。将 C 的签名包按 18 提交
和按 17 重放，CLI 分别因参数和 nonce 不匹配在本地拒绝。10225277
再次读回相同状态。上述两次拒绝没有产生链上工作包。

客户端 49 项、Python 12 项、Rust CLI 8 项测试通过。开发密钥文件实测
模式 0600，重复创建同一路径失败。隔离测试网已停止。

## 2026-12-12 上海时间 · Native Gateway 浏览器验收

隔离 Jamixir 0.8.1 六节点 tiny 网络，Bootstrap 0.2.0，Node 24.15.0，
Chromium 158.0.8127.0，Playwright Core 1.65.2，esbuild 0.28.2。
按 README 的 Native Gateway 步骤复现。浏览器与网关均在容器网络命名空间，
页面端口 5173，网关端口 8787。模拟页面曾被浏览器的回环访问限制拦截，
改为实际 HTTP 测试页面后通过。未开放宿主机端口或修改 Locus。

- 临时服务 3660420101，创建 slot 10225305，代码 79784 字节。
- 代码 BLAKE2b-256 为 `8fff13b2bcef6618ef478184b3f685d005a8bb39c5c3d3b2c9465dbe96bea12c`。
- 构建域为 `52f524a9f546d2d756889b3e6990713c9652c81d92ccda6f7fa90a74776c044d`。
- Bootstrap 工作包为 `279f731186f0d9701e8a53e8580afafde470a9a6179d6ec19e4833b54e972ba9`。

首轮浏览器直接使用 SDK 和网关完成发行与双向转账，三笔累积 slot 为
10225328、10225332、10225337。每个包提交两次，三个独立交易 ID
各产生一个工作包。重启网关后，10225340 读回相同的 75 / 25 和 nonce 2 / 1。
网关本地历史随进程重启清空，旧交易查询返回 404。非许可来源返回 403，
网关 /rpc 路径返回 404。

一次新账户测试工作包
`05a32f819d68ddad6e52b3f447da116ba6add201473093473f5f056e197cc448`
因锚点不在近期历史中返回 unknown。best 10225351 和 finalized 10225349
都报告 Failed，服务最后累积仍为 10225337，未创建账户，nonce 0。
网关没有自动重发。后续测试使用新的临时密钥。

重连验收中，每次提交后主动关闭首次订阅并重新连接，三次均按顺序收到
queued、submitted、finalized。对相同签名包再次提交，返回相同 ID。
A 为 ML-DSA-65，B 为 Ed25519。

| 操作 | 累积 slot | 工作包哈希 |
| --- | --- | --- |
| A 发行 100 | 10225354 | 1d6117a9f4b02cc47e957529c49f5d573b8b6d60ea1fac9762f23c7d3efec740 |
| A 向 B 转 30 | 10225361 | 177088cca00bb209a70faab52b4b92bf739a5f93bd5072e049dc64400503bcc6 |
| B 向 A 转 5 | 10225365 | 91e9cc5742984c394f2b4d34b5a07eedd3358d2a34c922b28258eb4ed80fed52 |

浏览器最终区块 10225365，区块头哈希为 `i/A3jUMge+v95wTQT0k3T//kc4j9du9DOkk6WEctQqs=`。
CLI 绕过网关在 slot 10225366 独立确认余额 75 / 25 和 nonce 2 / 1。
客户端 50 项、Python 16 项通过。已停止临时网关和网络。
