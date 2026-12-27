<p align="center">
  <img src="assets/logoWithBg.svg" alt="Yivacy IME" width="160">
</p>

<h1 align="center">Yivacy IME 字在输入法</h1>
<p align="center">字在本地 拼的自在</p>

<p align="center"><a href="https://yivacy.imly.ink">官网链接</a></p>

<p align="center">
  <a href="https://github.com/LiangYin233/YivacyIME/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/LiangYin233/YivacyIME/ci.yml?branch=main&label=CI" alt="CI"></a>
  <a href="https://github.com/LiangYin233/YivacyIME/releases/latest"><img src="https://img.shields.io/github/v/release/LiangYin233/YivacyIME?label=release" alt="Release"></a>
  <img src="https://img.shields.io/badge/Windows-10%2B%20x64-0078D4?logo=windows" alt="Windows 10+ x64">
  <img src="https://img.shields.io/badge/Rust-1.96-orange?logo=rust" alt="Rust 1.96">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green" alt="MIT"></a>
</p>

Yivacy IME 是使用 Rust 开发的中文输入法。**为全拼输入而设计**。隐私优先、输入准确。

## 特色

- **隐私优先**：完全离线，不连接任何远程服务器。
- **YivacyIME Language Model**：内置端侧的高智能轻量神经语言模型，结合上下文优化候选排序，同时提供下一字预测的能力。
- **Octagram**：兼容 Rime 词语搭配模型，利用词语间的搭配关系优化整句输入。
- **Rime 词库兼容**：支持导入 Rime `.dict.yaml` 格式的全拼、带调拼音、无编码及中英混合词库。
- **本地自学习**：根据你的输入习惯调整候选，学习数据只保存在本机。
- **纠错与表情**：支持多项拼音纠错和表情、符号输入。

## 平台

本项目仅包含 Windows 实现及跨平台的输入引擎。

如果需要在 Android 上使用 YivacyIME，请使用基于本项目的 [Fcitx5-Android 插件](https://github.com/LiangYin233/fcitx5-android-yivacyime)

## 许可证

项目主代码遵循 MIT。

随包分发的 语言模型和表情符号 的各自许可证另见 `/assets/reranker/LICENSES` `/assets/extensions/LICENSES`。

## 鸣谢

本项目的部分实现或设计参照了以下项目：

- [Rime（中州韵输入法引擎）](https://github.com/rime/librime)
- [Weasel（小狼毫）](https://github.com/rime/weasel)
- [Fcitx 5 Chinese Addon](https://github.com/fcitx/fcitx5-chinese-addons)
- [rime-ice（雾凇拼音）](https://github.com/iDvel/rime-ice)
- [rime-wanxiang（万象拼音）](https://github.com/amzxyz/rime_wanxiang)