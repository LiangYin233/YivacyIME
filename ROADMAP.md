# Yivacy IME 学习机制演进路线图（Roadmap）

本文档记录 Yivacy IME 用户学习与个性化排序机制的后续规划，聚焦于交互反馈驱动的学习质量提升、排序平衡与本地词库容量治理。

---

## 1. 负反馈与纠错抑制

- **竞争性降权（跳过即扣减）**：在同一编码下，若当前排名第一的候选为已学习词 A，但用户显式改选了候选 B（`changed_default == true`），除提升 B 的权重外，对被跳过的 A 小幅扣减 `effective_frequency`（例如乘以固定衰减系数或减去固定步长，下限为 `0.0`），基于交互频次消除错词霸屏。
- **上屏后回删撤销（Undo Learning）**：当用户上屏后紧接着连续退格删除刚提交的文本，或立即重打相同编码并改选其他候选时，对最近一次记录的学习事件执行反向扣减/撤销，降低误选对词库的污染。
- **候选栏快捷删词**：在候选窗口中为当前高亮的用户学习词条提供快捷键（如 `Shift+Delete`），直接调用底层 `LearningStore::delete_dictionary_entry` 从本地词库移除，无需进入设置界面。

---

## 2. 打分平衡与防频次滚雪球

- **Margin 感知更新与降权默认首位**：降低默认按首位上屏（`changed_default == false`）的权重增量，并引入被动攻击式（Passive-Aggressive）阈值判断——当首位候选分差已明显领先次位时不再继续累加频次，避免高频词无限滚雪球导致同音词难以切换。
- **利用 `LearningSelectionSignal.rank` 梯度加权**：在 `event_observation_weight` 中细化 `rank` 信号的使用（如第 2 位温和修正、跨页后位更高修正，并设置单次权重上限），替代当前仅基于 `changed_default` 的二值加权。
- **`preference_q16` 独立天花板**：为词条与词组的用户偏好分设置独立上限（`MAX_PREFERENCE_Q16`），防止长期累积的偏好分压过 Octagram 强语境分。
- **减少 `word_preference_q16` 跨读音串扰**：`user_context_unigram` 当前仅按词面 `text` 索引、不区分 `code`，容易导致多音字或简拼将某读音的偏好串扰到其他读音。后续对单字或读音敏感场景收敛到按 `(code, text)` 隔离的 `phrase_bonus_q16`。

---

## 3. 容量上限与高低水位淘汰策略

- **为自动学习短语表引入容量上限**：对 `user_entry` 设置合理的条数上限，同时保护 `user_permanent_entry` 与用户显式导入词条不被自动淘汰，控制启动加载与 `UserOverlay` 写时复制克隆开销。
- **高低水位 + 低频尾部淘汰（LFU / Space-Saving）**：将 `user_entry`、`user_context_unigram` 与 `user_context_bigram` 达到上限后的“直接丢弃新条目”策略，替换为高水位触发、批量淘汰最低 `effective_frequency`（优先清理 `frequency == 1` 的一次性噪声）至低水位（如 80%–85%），避免长期使用后学习能力僵化。
- **按价值截断加载与导出**：当上下文表加载或导出触及容量上限时，按 `effective_frequency DESC` 优先保留高价值条目，替代当前的字典序截断。

---

## 4. 学习配置的产品化拆分

- 在 `LearningParameters` 与设置界面中将单一的 `enabled` 开关拆分为更清晰的控制项：
  - **学习模式**：关闭 / 仅动态调频（不自动造词）/ 调频 + 自动造词
  - **最大自动造词字数上限**（默认 `6`，`0` 表示禁用自动造词）
  - **新词转永久阈值**（可配或按词长分层展示说明）
