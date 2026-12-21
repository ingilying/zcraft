# MC 26.3（Protocol 777）协议一致性审计与可执行修复计划

本文档对当前 ZCraft 仓库的协议实现（[`src/protocol/`](../src/protocol/)、[`src/server/connection.rs`](../src/server/connection.rs)、[`src/server/level/`](../src/server/level/)）逐项对照工作区 **Paper `26.3`（Protocol `777`、World DataVersion `5023`）** `STREAM_CODEC` 真值与 [`assets/generated/packets.json`](../assets/generated/packets.json) 进行全量审计，并给出 **8 个原子执行步骤（Step 1 – Step 8）**，在推进 Phase 8 之前彻底消除所有已知协议不一致与回归盲区。

---

## 1. 全量审计结论：当前协议基线与已定位的 9 项不一致

经自动化脚本逐一核对：
- **Packet ID 映射**：[`src/protocol/packets.rs`](../src/protocol/packets.rs) `pub mod ids` 中全部 **81 个** Handshake / Status / Login / Configuration / Play 常量均与 [`assets/generated/packets.json`](../assets/generated/packets.json) 一致；
- **核心 26.3 变更已对齐项**：`MoveEntityPos (54)` / `PosRot (55)` / `Rot (57)`、`BundleDelimiter (0)`、`LevelParticles (48)`、`Explode (36)`、`SectionBlocksUpdate (86)`、`BossEvent (9)`、`EntityDataSerializers` ID 及 `Villager`/`AgeableMob` 索引均已对齐 Paper 26.3。

**仍存在 9 项明确协议不一致（按严重度分级）**：

| 编号 | 级别 | 代码位置 | 与 Paper 26.3（Protocol 777）的真实不一致 |
| :---: | :---: | :--- | :--- |
| **PROTO-1** | **P0** | [`src/protocol/packets.rs`](../src/protocol/packets.rs) `ids::CONFIG_CB_DISCONNECT (2)` / `ids::PLAY_CB_DISCONNECT (32)` | 仅声明了常量，**无编码器实现**；MC 26.3 中 Configuration/Play 断线包必须编码为 **Network NBT TextComponent**（`ComponentSerialization.TRUSTED_CONTEXT_FREE_STREAM_CODEC`），不同于 `LOGIN_CB_DISCONNECT (0)` 的 JSON 字符串。当前服务端异常断流只能直接关闭 TCP，客户端报连接重置而非友好提示。 |
| **PROTO-2** | **P0** | [`src/server/connection.rs`](../src/server/connection.rs)（第 906 行）、[`src/protocol/packets.rs`](../src/protocol/packets.rs) | `PLAY_SB_MOVE_PLAYER_ROT (32)` 被空分支静默丢弃，且缺失 `PLAY_SB_MOVE_PLAYER_STATUS_ONLY (33)`（`flags: u8`）。玩家原地转头或原地切换 `on_ground` 时服务端位姿完全不更新，导致他人视角不同步、射箭/末影珍珠朝向错误与摔落伤害判定失准。 |
| **PROTO-3** | **P0** | [`src/server/level/combat.rs`](../src/server/level/combat.rs)（第 707 行）、[`src/protocol/packets.rs`](../src/protocol/packets.rs) `encode_respawn` | 死亡重生调用 `encode_respawn(&overworld, game_mode_id, 0)`，硬编码 `dimension_type_id = 0`、`is_flat = true`、`sea_level = 63`、`hashed_seed = 0`、`previous_game_type = -1`，在 Noise 地形或非默认维度下重生会污染客户端环境雾效、生物群系混淆种子与维度类型。 |
| **PROTO-4** | **P0** | [`src/protocol/item_codec.rs`](../src/protocol/item_codec.rs) | `ItemComponents` 仅覆盖 6 个组件且 `encode_components` 写死 `removed = 0`；`decode_network_trusted` 遇到任何其余组件直接返回 `Err`；`decode_network_untrusted` 丢弃其余组件，导致创造模式或容器内携带 `lore`、`stored_enchantments`、`dyed_color`、`custom_data`、`attribute_modifiers`、`trim` 等组件的物品属性丢失或解码失败。 |
| **PROTO-5** | **P1** | [`src/protocol/packets.rs`](../src/protocol/packets.rs) `encode_player_info_add`、[`src/server/command.rs`](../src/server/command.rs) | `ClientboundPlayerInfoUpdatePacket (71)` 仅支持 `ADD_PLAYER \| UPDATE_LISTED`，缺少 `UPDATE_GAME_MODE (0x04)` / `UPDATE_LATENCY (0x10)` / `UPDATE_DISPLAY_NAME (0x20)`。玩家加入和 `/gamemode` 切换时未广播 `UPDATE_GAME_MODE`，导致 Tab 列表与旁观者半透明渲染在其他客户端脱节。 |
| **PROTO-6** | **P1** | [`src/server/connection.rs`](../src/server/connection.rs)、[`src/protocol/packets.rs`](../src/protocol/packets.rs) `decode_client_information` | `PLAY_SB_CLIENT_INFORMATION (13)` 未接入 Play 阶段（仅 Configuration 阶段处理），且 `decode_client_information` 丢弃了 `view_distance`、`chat_visibility`、`chat_colors`、`text_filtering`、`allows_listing`、`particle_status`。玩家局内改皮肤/主手/视距时服务端不响应。 |
| **PROTO-7** | **P1** | [`src/protocol/packets.rs`](../src/protocol/packets.rs) `encode_add_entity`、[`src/server/level/projectiles.rs`](../src/server/level/projectiles.rs) | `encode_add_entity` 硬编码 `velocity = 0`（`0u8`）与 `data = 0`，未透传真实 `LpVec3` 初速度与实体 `data`（如投射物发射者 ID、掉落物弹出速度），导致原版客户端生成首帧轨迹跳变。 |
| **PROTO-8** | **P1** | [`src/protocol/packets.rs`](../src/protocol/packets.rs) `ServerboundContainerClick`、[`src/server/level/inventory.rs`](../src/server/level/inventory.rs) | `ServerboundContainerClick::decode` 未消费尾部 `changed_slots`（`Map<i16, HashedStack>`）与 `carried_item`（`HashedStack`），且服务端未比对 `state_id` 失步时强制重发 `ContainerSetContent (18)`，易导致客户端预测背包与服务端状态分叉。 |
| **PROTO-9** | **P1/P2** | [`src/protocol/packets.rs`](../src/protocol/packets.rs)、[`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs) | 1. 缺失 `ClientboundUpdateAttributesPacket (134)`（药水/装备修改移速与最大生命值时客户端本地预测失步）；<br>2. `pub mod ids` 依赖手工维护，缺少编译期/单测自动对照 `assets/generated/packets.json` 的防漂移校验；<br>3. `VanillaHeadlessClient.java` 尚未覆盖上述全部新旧包与边界字段。 |

---

## 2. 执行准则与防回归红线

1. **以 Paper 26.3 `STREAM_CODEC` 为唯一真值**：任何字段类型（如 `VarInt` vs `u8`、`Network NBT` vs `JSON String`、`holderRegistry` vs `holder`）必须先核对 `Paper/paper-server/src/minecraft/java/...` 再编码。
2. **零 `unsafe` 与严格模块 DAG**：保持 `unsafe_code = "forbid"`，协议编解码集中在 `src/protocol/`，不反向依赖 `src/server/`。
3. **每步原子门禁**：每完成 1 个 Step 必须全部通过：
   - `cargo fmt --all -- --check`
   - `cargo clippy --all-targets -- -D warnings`
   - `cargo test --all-targets`（并在存在 JDK 环境时跑通 `cargo test --test vanilla_headless_client`）

---

## 3. 八步原子执行计划（Step 1 – Step 8）

### Step 1（PROTO-1 & PROTO-9b）：Packet ID 自动防漂移校验与 Configuration/Play NBT 断线包

- **目标**：建立 `packets.json` 自动化校验护城河，补齐 `CONFIG_CB_DISCONNECT (2)` 与 `PLAY_CB_DISCONNECT (32)` 合法 NBT 编码器。
- **变更文件**：
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)
  - 修改 [`src/server/connection.rs`](../src/server/connection.rs)
- **核心设计**：
  - 在 `src/protocol/packets.rs` 单元测试中直接解析 `assets/generated/packets.json`，对 `pub mod ids` 全部常量做 **100% 双向断言**（ID 与 `identifier` 精确匹配，杜绝后续新增/升级协议时手滑写错 ID）；
  - 新增 `encode_disconnect(reason_text: &str) -> Result<Vec<u8>>`（编码为 MC 26.3 `ComponentSerialization.TRUSTED_CONTEXT_FREE_STREAM_CODEC` 兼容的 Network NBT 复合标签 `{"text": ...}`），供 `CONFIG_CB_DISCONNECT (2)` 与 `PLAY_CB_DISCONNECT (32)` 共用；
  - 区分命名与文档：`encode_login_disconnect` 仅用于 `LOGIN_CB_DISCONNECT (0)`（JSON 字符串），Play/Configuration 异常退出路径统一改为发送 `encode_disconnect`。
- **验证标准**：单测断言全部 `ids::*` 与 `assets/generated/packets.json` 100% 匹配，且 `encode_disconnect` 解码回 `NbtTag::Compound` 零剩余字节。

---

### Step 2（PROTO-2）：补全 `ServerboundMovePlayerPacket.Rot (32)` 与 `StatusOnly (33)`

- **目标**：修复玩家原地转头与原地 `on_ground` 变更时服务端状态不同步的缺陷。
- **变更文件**：
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)
  - 修改 [`src/server/connection.rs`](../src/server/connection.rs)
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)
- **核心设计**：
  - 在 `ids` 新增 `PLAY_SB_MOVE_PLAYER_STATUS_ONLY: i32 = 33`；
  - 在 `src/protocol/packets.rs` 实现 `ServerboundMovePlayerRot { yaw: f32, pitch: f32, flags: u8 }` 与 `ServerboundMovePlayerStatusOnly { flags: u8 }`（精确对齐 `ServerboundMovePlayerPacket.java` 26.3 `STREAM_CODEC`）；
  - 在 `LevelAction` 中支持仅更新旋转/落地状态（或扩展 `PlayerMove` 使用 `position: Option<Vec3>`），在 `connection.rs` `dispatch_play_packet` 接入 `PLAY_SB_MOVE_PLAYER_ROT` 与 `PLAY_SB_MOVE_PLAYER_STATUS_ONLY`；
  - `ServerLevel` 收到纯转头更新时更新 `entity.transform.yaw/pitch/on_ground` 并标记 `dirty_transform = true`，触发 Step 6 差分广播 `MoveEntityRot (57)` + `RotateHead (85)`；收到 `StatusOnly` 时正确触发落地摔落伤害结算。
- **验证标准**：单测覆盖 `Rot (32)` / `StatusOnly (33)` 编解码往返；集成测试验证玩家原地转头后同视野其他玩家立即收到 `MoveEntityRot (57)` + `RotateHead (85)`。

---

### Step 3（PROTO-3）：修复 `ClientboundRespawnPacket (84)` 维度元数据一致性

- **目标**：消除死亡重生时硬编码 `dimension_type_id = 0` / `is_flat = true` / `hashed_seed = 0` 的协议失真。
- **变更文件**：
  - 修改 [`src/server/level/combat.rs`](../src/server/level/combat.rs)
  - 修改 [`src/server/level/dimension.rs`](../src/server/level/dimension.rs)
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)（标记或移除不安全的默认硬编码 `encode_respawn`）
- **核心设计**：
  - 在 `ServerLevel::handle_player_respawn` 中从 `self.dimensions.get(target_dim)` 与 `self.level_data` 读取真实的 `dimension_type_id`、`hashed_seed`（`sha256_first_8_bytes(seed)`，与 `ClientboundPlayLoginPacket` 保持同一计算函数）、`sea_level`、`is_flat`、`previous_game_type` 与 `portal_cooldown`，统一构造完整 `ClientboundRespawnPacket` 发送；
  - 统一 `ClientboundPlayLoginPacket` 与 `ClientboundRespawnPacket` 共享 `CommonPlayerSpawnInfo` 结构体编码逻辑，彻底消除两处手写字段漂移的可能。
- **验证标准**：单测验证 `CommonPlayerSpawnInfo` 在 Login 与 Respawn 编码字节完全一致；集成测试验证在 `Noise` 主世界死亡重生后客户端收到的 `is_flat == false` 且 `dimension_type_id` / `sea_level` 与初始 `PlayLogin` 完全一致。

---

### Step 4（PROTO-4）：扩展 `ItemComponents` 编解码与未知组件透明透传（`removed` + 常见原版组件）

- **目标**：补齐 `ItemStack` 网络组件编解码的完整性，彻底避免创造模式/容器操作时丢失物品组件或报错。
- **变更文件**：
  - 修改 [`src/entity/item.rs`](../src/entity/item.rs)
  - 修改 [`src/protocol/item_codec.rs`](../src/protocol/item_codec.rs)
- **核心设计**：
  - 在 `ItemComponents` 中新增：
    - 常用原版组件支持：`lore: Vec<String>`（`minecraft:lore`）、`stored_enchantments: Vec<(u16, u8)>`（`minecraft:stored_enchantments`）、`dyed_color: Option<i32>`（`minecraft:dyed_color`）、`custom_data: Option<NbtCompound>`（`minecraft:custom_data`）、`max_stack_size: Option<i32>`（`minecraft:max_stack_size`）、`repair_cost: Option<i32>`（`minecraft:repair_cost`）；
    - `removed_components: Vec<u32>`（完整编码/解码 `negative` 列表，不再写死 `0`）；
    - `raw_unknown: Vec<(u32, Vec<u8>)>`（在 `decode_network_untrusted` 收到未解析的带长度前缀组件时按原始字节保留，原样写回，实现无损透传！）。
  - 核对每个新增组件的 Paper 26.3 `DataComponents` `STREAM_CODEC`（如 `minecraft:lore` 为 `List<Component>`、`minecraft:dyed_color` 在 26.3 为单 `i32` RGB、`minecraft:stored_enchantments` 复用 `ItemEnchantments.STREAM_CODEC`、`minecraft:custom_data` 为 Network NBT Compound）。
- **验证标准**：单测覆盖上述全部新增组件 + `removed_components` + 未知组件透传的 `trusted` / `untrusted` / NBT 双向往返，零数据丢失。

---

### Step 5（PROTO-5 & PROTO-6）：补全 `PlayerInfoUpdate` 动作集与 Play 阶段 `ClientInformation (13)`

- **目标**：对齐 Tab 列表状态更新与局内客户端设置同步。
- **变更文件**：
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)
  - 修改 [`src/server/connection.rs`](../src/server/connection.rs)
  - 修改 [`src/server/command.rs`](../src/server/command.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/player_state.rs`](../src/server/level/player_state.rs)
- **核心设计**：
  - **扩展 `ClientboundPlayerInfoUpdatePacket (71)`**：
    - `encode_player_info_add` 同步包含 `ADD_PLAYER (0x01) | UPDATE_GAME_MODE (0x04) | UPDATE_LISTED (0x08)`（写入玩家真实 `GameMode`）；
    - 新增 `encode_player_info_gamemode(uuid, game_mode)`（`0x04`）、`encode_player_info_latency(uuid, ping_ms)`（`0x10`）与 `encode_player_info_display_name(uuid, Option<&str>)`（`0x20`）；
    - 在 `/gamemode` 切换游戏模式时同步向全服广播 `encode_player_info_gamemode`。
  - **补全 `ClientInformation`（Configuration `0` + Play `13`）**：
    - 在 `ids` 新增 `PLAY_SB_CLIENT_INFORMATION: i32 = 13`；
    - 将 `decode_client_information` 升级为返回完整 `ClientInformation { language, view_distance, chat_visibility, chat_colors, skin_parts, main_hand, text_filtering, allows_listing, particle_status }`，严格按 `ClientInformation.java` 顺序读完全部 9 个字段（零残余字节）；
    - 在 `connection.rs` `dispatch_play_packet` 接入 `PLAY_SB_CLIENT_INFORMATION`，转发至 `ServerLevel` 动态更新玩家的 `skin_parts`、`main_hand` 与有效 `view_distance`（取 `min(client_vd, server_vd)`），即时广播 `SetEntityData` 与增量区块流。
- **验证标准**：单测验证 `ClientInformation` 9 字段零残余解码与 `PlayerInfoUpdate` 各动作位掩码；集成测试验证局内发送 `PLAY_SB_CLIENT_INFORMATION` 后皮肤/主手与区块视野即时刷新，切换 `/gamemode spectator` 后其他玩家收到 `UPDATE_GAME_MODE`。

---

### Step 6（PROTO-7 & PROTO-8）：`AddEntity` 初速度/数据透传与 `ContainerClick` 完整解码及 `state_id` 同步

- **目标**：消除投射物/掉落物首帧跳变与高频容器点击时的背包状态分叉。
- **变更文件**：
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)
  - 修改 [`src/server/level/projectiles.rs`](../src/server/level/projectiles.rs)、[`src/server/level/inventory.rs`](../src/server/level/inventory.rs)、[`src/server/level/block_entities/containers.rs`](../src/server/level/block_entities/containers.rs)
- **核心设计**：
  - **扩展 `encode_add_entity_with_motion`**：
    - 保留 `encode_add_entity` 便捷包装，新增 `encode_add_entity_full(entity_id, uuid, entity_type_id, pos, velocity, yaw, pitch, head_yaw, data)`，使用已对齐 26.3 的 `write_lp_vec3(&mut w, velocity)` 写入真实初速度与 `data`（箭矢/火球传入发射者 `owner_id`、掉落物传入弹出速度）；
  - **完整解码 `ServerboundContainerClickPacket (18)` 与 `state_id` 校验**：
    - 在 `ServerboundContainerClick::decode` 中继续完整消费 `changed_slots`（`VarInt count` + `[i16 slot, HashedStack]*`，上限 128）与 `carried_item`（`HashedStack`：按 Paper 26.3 `HashedStack.STREAM_CODEC` 布局 `bool present -> item_id: VarInt, count: VarInt, added_hashes: Map<VarInt, i32>, removed: List<VarInt>`），确保零残余字节且防止畸形截断包；
    - 在玩家打开容器/背包状态上递增维护 `state_id: i32`，若客户端发来的 `click.state_id != server_state_id`，操作结束后强制下发一次 `ContainerSetContent (18)` 纠偏同步。
- **验证标准**：单测验证 `ServerboundContainerClick` 带非空 `changed_slots` 与 `HashedStack` 完整解码零残余；`encode_add_entity_full` 写入非零 `LpVec3` 与 `data` 可被原版 26.3 解码还原。

---

### Step 7（PROTO-9a）：补齐 `ClientboundUpdateAttributesPacket (134)` 同步属性修饰符

- **目标**：在药水效果或穿戴装备改变移速、最大生命值、护甲/攻击速度时同步客户端属性，保证客户端本地预测与服务端物理完全一致。
- **变更文件**：
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)
  - 修改 [`src/server/level/effects.rs`](../src/server/level/effects.rs)、[`src/server/level/inventory.rs`](../src/server/level/inventory.rs)
- **核心设计**：
  - 核对 Paper 26.3 `ClientboundUpdateAttributesPacket.java` `STREAM_CODEC`（ID `134`）：
    - `entity_id: VarInt`
    - `properties: List<AttributeSnapshot>`：每项包含 `attribute: Holder<Attribute>`（`ByteBufCodecs.holderRegistry(Registries.ATTRIBUTE)` → `VarInt(attr_id)`）、`base: f64`、`modifiers: List<AttributeModifier>`（`id: Identifier`, `amount: f64`, `operation: VarInt(0=AddValue, 1=AddMultipliedBase, 2=AddMultipliedTotal)`）；
  - 在 [`src/protocol/packets.rs`](../src/protocol/packets.rs) 实现 `AttributeSnapshot`、`AttributeModifier` 与 `encode_update_attributes (134)`；
  - 在玩家获得/移除速度（`speed`）、缓慢（`slowness`）、生命提升等状态效果，或穿脱盔甲时向玩家推送 `PLAY_CB_UPDATE_ATTRIBUTES (134)`。
- **验证标准**：单测验证 `encode_update_attributes` 字段顺序与字节布局精确匹配 Paper 26.3；集成测试验证施加 `minecraft:speed` 效果后玩家收到 `PLAY_CB_UPDATE_ATTRIBUTES (134)`。

---

### Step 8（全链路验证）：MC 26.3 真实字节码互操作回归（`"protocol_parity"` 场景）

- **目标**：使用真实 MC 26.3 客户端 `StreamCodec` 端到端验证 Step 1 – Step 7 修复的全部协议包零 `DecoderException`。
- **变更文件**：
  - 修改 [`tools/vanilla-client-test/VanillaHeadlessClient.java`](../tools/vanilla-client-test/VanillaHeadlessClient.java)
  - 修改 [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs)
- **核心设计**：
  - 在 `VanillaHeadlessClient.java` 新增 `"protocol_parity"` 场景，验证真实 MC 26.3 客户端：
    1. 发送 `ServerboundMovePlayerPacket.Rot (32)`、`StatusOnly (33)`、`ServerboundClientInformationPacket (13)`、`ServerboundContainerClickPacket (18)`（含 `HashedStack`）；
    2. 无损解码 `ClientboundPlayerInfoUpdatePacket (71)`（含 `UPDATE_GAME_MODE`）、`ClientboundRespawnPacket (84)`（Noise 地形真实 `CommonPlayerSpawnInfo`）、`ClientboundAddEntityPacket (1)`（带非零 `LpVec3` 初速度与 `data`）、`ClientboundUpdateAttributesPacket (134)`、扩展 `ItemComponents`（`lore`/`stored_enchantments`/`dyed_color`/`custom_data`/`removed`）以及 `ClientboundDisconnectPacket (32)`（NBT 文本组件）；
    3. 断言 `packetErrors == 0` 且所有解码字段与服务端预期 100% 一致。
  - 在 `tests/vanilla_headless_client.rs` 增强 JDK 探测（优先 `JAVA_HOME`，回退常见 Homebrew/macOS JDK 路径，缺失时给出明确安装指引）。
- **验证标准**：`cargo test --all-targets` 全绿，真实 MC 26.3 字节码互操作全部场景零解码错误。

---

## 4. 依赖关系与执行顺序

```mermaid
flowchart TD
    S1["Step 1: packets.json 自动防漂移校验 + NBT Disconnect (2/32)"] --> S8["Step 8: MC 26.3 真实字节码互操作回归 (protocol_parity)"]
    S2["Step 2: MovePlayer.Rot (32) & StatusOnly (33)"] --> S8
    S3["Step 3: 统一 CommonPlayerSpawnInfo & 修复 Respawn (84)"] --> S8
    S4["Step 4: ItemComponents 扩展、removed 与未知组件透传"] --> S6["Step 6: AddEntity 初速度/data + ContainerClick 完整解码"]
    S5["Step 5: PlayerInfoUpdate 动作集 + Play ClientInformation (13)"] --> S8
    S6 --> S8
    S7["Step 7: UpdateAttributes (134) 属性修饰符同步"] --> S8
```
