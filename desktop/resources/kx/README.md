# Anycubic Kobra X 0.4 mm 切片配置

配置来源为 [OrcaSlicer 的 Anycubic 预设](https://github.com/OrcaSlicer/OrcaSlicer/tree/11cb6eadf87bcb91b16ac900852883ac2bd13bd0/resources/profiles/Anycubic)，版本 02.04.00.15，提交 `11cb6eadf87bcb91b16ac900852883ac2bd13bd0`。[上游许可](LICENSE.txt) 为 GNU AGPL v3。此处是 2026-12-29 整理的派生配置。

`profiles.json` 由 PrintDock 在编译时嵌入。其 `chains` 按子配置到父配置的顺序列出全部源文件，路径相对上述 Anycubic 目录。可按以下步骤重建。

1. 分别从每条继承链的末尾向前合并顶层字段，子项整体覆盖父项。去掉元数据 `type`、`name`、`from`、`instantiation`、`inherits`、`version`、`setting_id`、`description`、`renamed_from` 及 `compatible_printers`、`compatible_prints` 和对应的 `_condition` 字段。
2. 将 0.20 mm Standard 工艺叠加至 0.4 mm 机型，写入 `base`，保留上游 G9111 启动、换料及关机脚本。工艺文件名带 `0.4 nozzle`，预设显示名为 `0.20mm Standard @Anycubic Kobra X`。
3. 耗材按 `filament_type` 写入 `materials`。把 `filament_id` 改为 `filament_ids`，把单元素耗材数组展开为单值。按机器的 `nozzle_type=hardened_steel`，以存在的 `_HS` 字段覆盖对应通用值，再去掉 `_HS` 和 `_BRASS` 字段。可参考[喷嘴类型与温度字段说明](https://github.com/prma85/anycubic-profiles/blob/main/SKILLS.md#5-nozzle-material-temperature-rules)。
4. 运行时按实际用料排列恢复数组，[OrcaSlicer 的默认冲刷量](https://github.com/OrcaSlicer/OrcaSlicer/blob/11cb6eadf87bcb91b16ac900852883ac2bd13bd0/src/libslic3r/PrintConfig.cpp) 为进料和退料各 140 mm³、不同通道间 280 mm³。实际颜色、工艺改动和当前板型由 `desktop/src/three_mf/kx/profile.rs` 写入。

## 本项目的切片默认值

Snapmaker Orca 2.4.1 会校验切料长回抽距离须在 10–18 mm 之间。上游 KX 机型的总开关和喷头开关均关闭，距离为 0。仅当这三个值与源配置完全一致时，PrintDock 在交给 CLI 前省略未使用的距离字段，两个开关仍保持关闭。

[厂商产品页](https://store.anycubic.com/products/kobra-x) 标注标配硬化钢 0.4 mm 喷嘴及 PEI 弹簧钢板。上游机型支持多种板型，未指定当前安装的板。PrintDock 选用 `Textured PEI Plate`，开印前需核对实物。

| 配置 | 首层喷嘴 | 后续喷嘴 | 首层及后续床温 |
| --- | --- | --- | --- |
| Anycubic PLA | 220 °C | 220 °C | 60 °C |
| Anycubic PETG | 230 °C | 230 °C | 75 °C |
| Anycubic TPU 95A | 215 °C | 210 °C | 60 °C |

TPU 95A 预设仅提供后续喷嘴的硬化钢温度，首层沿用该耗材明确指定的通用首层值。仅支持单色外置供料。上游 ABS、ASA 和 PVA 的通用喷嘴温度与其给出的温度范围冲突，本版本未引入这些耗材。
