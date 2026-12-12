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
