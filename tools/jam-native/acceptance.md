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
