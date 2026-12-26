#!/usr/bin/env python3
"""Author and build the Yivacy candidate evaluation benchmark.

The benchmark is written session by session rather than derived from word
lists.  ``next`` prints one concrete authoring brief; an author writes the
matching realistic session record; ``submit`` validates it and appends it to
the authored source file; ``build`` compiles the source into the harness
fixtures and verifies the result byte for byte with ``--check``.

Composition records describe one user typing moment:
  * ``expected`` is the Chinese text the user commits.
  * Full-spelling codes are derived from ``expected`` with ``pypinyin`` plus
    reviewed polyphone overrides; a record only supplies ``code`` for
    variants and extension modes.
  * Context is either ``session`` (``before_text`` chunks committed in order,
    or explicit ``before_steps``) or ``host`` (surrounding text supplied as
    ``context``).  No-context records use neither.
  * ``pair`` labels two counterfactual sides of one context conflict.  Labels
    are local to one submission batch and become global identifiers on submit.
  * ``group`` labels a control/variant pair for ``variant-correction``.
  * ``phrase-promotion`` personalization cases seed ``learning_events`` with
    ``phrase_mode: "promote_when_mature"`` and canonical ``token_path``
    syllable readings at or above the length-tiered promotion threshold.

Prediction records describe one ``predict_next`` request:
  * ``scenario`` is ``prediction-character``, ``prediction-learned`` or
    ``prediction-fusion`` and determines the prediction source mode.
  * ``left_context`` is the text before the caret and ``expected`` the next
    character or learned word.
  * Learned and fusion records require ``learning_events``; bigram events use
    ``previous_word`` and ``text`` as the predicted next word.

Run ``python tools/dev/candidate-bench.py next --help`` for the workflow.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path

from pypinyin import lazy_pinyin

ROOT = Path(__file__).resolve().parents[2]
SOURCE = Path(__file__).resolve().with_name("candidate-bench-sessions.jsonl")
FIXTURES = ROOT / "tests" / "fixtures"
EXTENSIONS = ROOT / "assets" / "extensions"

SPLITS = ("regression", "calibration")

# Scenario quotas: (fixed regression, independent calibration).
COMPOSITION_QUOTAS = {
    "no-context-character": (150, 38),
    "context-character": (400, 100),
    "no-context-word": (450, 112),
    "context-word": (500, 125),
    "no-context-short": (400, 100),
    "context-short": (400, 100),
    "no-context-long": (450, 112),
    "context-long": (450, 113),
    "variant-correction": (160, 40),
    "session": (160, 40),
    "personalization": (104, 26),
    "extension": (80, 20),
}
PREDICTION_QUOTAS = {
    "prediction-character": (160, 40),
    "prediction-learned": (80, 20),
    "prediction-fusion": (80, 20),
}
QUOTAS = {**COMPOSITION_QUOTAS, **PREDICTION_QUOTAS}

TARGET_LENGTHS = {
    "no-context-character": (1, 1),
    "context-character": (1, 1),
    "no-context-word": (2, 4),
    "context-word": (2, 4),
    "no-context-short": (5, 9),
    "context-short": (5, 9),
    "no-context-long": (10, 18),
    "context-long": (10, 18),
    "variant-correction": (2, 4),
    "session": (2, 12),
    "personalization": (2, 8),
}

CONTEXT_SCENARIOS = {
    "context-character",
    "context-word",
    "context-short",
    "context-long",
}
NO_CONTEXT_SCENARIOS = {
    "no-context-character",
    "no-context-word",
    "no-context-short",
    "no-context-long",
}
VARIANT_KINDS = ("initials", "mixed", "omission", "transpose", "neighbor")
SESSION_KINDS = ("partial-selection", "backspace", "punctuation", "reset", "continuous")
EXTENSION_KINDS = ("emoji-lookup", "symbol-lookup", "number-mode", "time-mode")
PERSONALIZATION_KINDS = ("frequency-learning", "phrase-promotion", "bigram-context")
ALLOWED_PHRASE_MODES = ("context_only", "frequency_only", "promote_when_mature")
SHORT_PHRASE_PROMOTION_MAX_CHARS = 4
SHORT_PHRASE_PROMOTION_THRESHOLD = 2
LONG_PHRASE_PROMOTION_THRESHOLD = 3
MAX_AUTO_LEARN_CHARS = 6
PREDICTION_SCENARIOS = {
    "prediction-character": ("neural", "neural"),
    "prediction-learned": ("learned", "learned-bigram"),
    "prediction-fusion": ("fusion", "fusion"),
}

ALLOWED_MECHANISMS = {
    "base",
    "polyphone",
    "segmentation",
    "proper-noun",
    "neutral-control",
    "context-pair",
    "host-context",
    "session-context",
    "rerank-contextual",
    "rerank-long",
    "gram",
    "control",
    *VARIANT_KINDS,
    *SESSION_KINDS,
    *EXTENSION_KINDS,
    *PERSONALIZATION_KINDS,
    "bigram-contrast",
    "neural",
    "learned-bigram",
    "fusion",
}
CONTEXT_MECHANISMS = {
    "rerank-contextual",
    "rerank-long",
    "gram",
    "host-context",
    "session-context",
    "context-pair",
    "neutral-control",
}
NO_CONTEXT_MECHANISMS = {
    "base",
    "polyphone",
    "segmentation",
    "proper-noun",
    "neutral-control",
}

DOMAINS = (
    "daily-chat",
    "work-office",
    "learning",
    "shopping-service",
    "travel",
    "health",
    "finance-admin",
    "tech-dev",
    "content-social",
    "gaming",
    "food-home",
    "family",
    "sports",
    "proper-noun",
    "specialized",
)
DOMAIN_ROTATION = (
    "daily-chat",
    "daily-chat",
    "daily-chat",
    "work-office",
    "work-office",
    "work-office",
    "learning",
    "learning",
    "shopping-service",
    "shopping-service",
    "travel",
    "travel",
    "health",
    "health",
    "finance-admin",
    "finance-admin",
    "tech-dev",
    "tech-dev",
    "content-social",
    "gaming",
    "food-home",
    "food-home",
    "family",
    "sports",
    "proper-noun",
    "specialized",
    "specialized",
)
SCENE_HINTS = {
    "daily-chat": (
        "给家人发微信说晚饭和回家时间",
        "朋友约周末吃饭或看电影",
        "和室友商量家务、快递或水电",
        "给物业发消息报修或询问停车",
        "在小区群里回复邻居并确认事项",
        "安慰或鼓励一位心情不好的朋友",
        "给长辈发节日问候或提醒天气",
        "和伴侣商量购物清单与出行安排",
    ),
    "work-office": (
        "给同事发消息确认会议改期或补充材料",
        "写周报同步本周进度与下周计划",
        "回复客户邮件说明报价与交付时间",
        "在项目群同步上线计划或风险",
        "向上级汇报延期原因和补救方案",
        "整理会议纪要并分配给相关负责人",
        "填写报销说明或申请采购",
        "给接手同事写工作交接事项",
    ),
    "learning": (
        "课堂笔记里记录老师刚讲的知识点",
        "做作业时写下解题步骤或答案",
        "向老师或助教提问不理解的概念",
        "和同学讨论小组作业分工",
        "写读书笔记或摘录一句印象深的话",
        "整理期末复习提纲和易错点",
        "写论文或实验报告中的一段论述",
        "给学弟学妹说明选课或报名流程",
    ),
    "shopping-service": (
        "咨询客服商品尺寸、库存或发货时间",
        "申请退换货并说明商品问题",
        "给外卖订单补充口味或配送备注",
        "预约上门维修并描述故障",
        "联系快递员修改收货地址或时间",
        "填写商品评价并说明使用感受",
        "向商家询问优惠券和会员积分",
        "下单前比较两款商品并询问差别",
    ),
    "travel": (
        "查路线或给司机发送上车位置",
        "向酒店确认入住时间和停车",
        "咨询车票机票退改签规则",
        "询问景点开放时间与预约方式",
        "分享旅行途中见闻给朋友",
        "安排周末短途出游行程",
        "询问行李托运和安检注意事项",
        "向民宿房东询问周边吃饭地点",
    ),
    "health": (
        "向医生描述最近的症状和持续时间",
        "预约挂号或询问科室位置",
        "咨询药品用法用量和注意事项",
        "预约体检并确认空腹要求",
        "记录运动、睡眠和饮食情况",
        "陪家人看病时和护士沟通",
        "询问化验单上某项指标的含义",
        "向康复师反馈锻炼后的感受",
    ),
    "finance-admin": (
        "咨询银行转账限额或到账时间",
        "填写报销单并说明费用用途",
        "在政务大厅询问办理材料",
        "咨询社保、公积金或个税事项",
        "和对方沟通合同条款与付款节点",
        "给财务补充发票抬头和税号",
        "统计本月预算和固定支出",
        "设置缴费提醒并核对账单",
    ),
    "tech-dev": (
        "写提交说明或解释本次修改原因",
        "写线上故障报告与处理经过",
        "和同事讨论接口字段与边界情况",
        "在产品评审会上记录需求变更",
        "处理运维告警并同步排查进展",
        "编写测试用例和复现步骤",
        "补充技术文档里的使用说明",
        "给开源项目提交问题描述",
    ),
    "content-social": (
        "给朋友圈配一段日常文案",
        "写短视频口播稿的开头几句",
        "回复评论区里的观众留言",
        "修改公众号推文的小标题",
        "直播时介绍手里的产品",
        "在社区论坛发帖求助或分享",
        "给摄影作品写一句说明",
        "写一段读书摘抄和感想",
    ),
    "gaming": (
        "组队时和队友沟通战术",
        "在群里讨论副本攻略",
        "回复直播弹幕或粉丝群消息",
        "写公会活动公告和集合时间",
        "和玩家商量装备交易价格",
        "讨论最近一场比赛的阵容",
        "给角色写一段背景设定",
        "约朋友晚上一起开黑",
    ),
    "food-home": (
        "点菜时说明忌口和口味",
        "写下菜谱步骤或火候提醒",
        "给家人留条说明饭菜位置",
        "整理衣柜、书架或厨房收纳",
        "提醒给绿植浇水或换盆",
        "安排宠物喂食和遛弯",
        "商量家务分工和值日表",
        "和房东沟通维修或续租",
    ),
    "family": (
        "记录孩子今天的学习和作息",
        "在家长群回复老师通知",
        "安排周末亲子活动",
        "提醒老人按时吃药或添衣",
        "和兄弟姐妹商量家庭聚会",
        "给孩子讲解一道题",
        "列一份家庭采购清单",
        "和家人讨论假期安排",
    ),
    "sports": (
        "约球友周末踢球或打羽毛球",
        "记录跑步距离和配速",
        "讨论一场比赛的关键回合",
        "咨询运动鞋或护具尺码",
        "向教练请教动作要领",
        "计划爬山路线和装备",
        "提醒朋友游泳前热身",
        "在运动群发布打卡消息",
    ),
    "proper-noun": (
        "输入一个地名、路名或站名",
        "输入一个人的姓名和称呼",
        "输入品牌、门店或公司名称",
        "输入书名、影视名或作品名",
        "输入医院、学校等机构名称",
        "输入药名、菜品名或型号名",
        "输入外国地名或人名的中文译名",
        "输入活动、赛事或展会名称",
    ),
    "specialized": (
        "电子电路或通信领域的术语说明",
        "机械、材料或制造工艺中的表述",
        "生物、医学或农业领域的专业表达",
        "化学、化工或环境领域的术语",
        "法律、金融或审计语境中的句子",
        "历史、地理或考古语境中的叙述",
        "数学、统计或计算机理论的表达",
        "天文、气象或地质领域的表述",
    ),
}

ADJACENT = dict(
    a="s", b="n", c="v", d="f", e="r", f="g", g="f", h="j", i="o",
    j="k", k="l", l="k", m="n", n="m", o="p", p="o", q="w", r="f",
    s="a", t="y", u="i", v="f", w="e", x="c", y="u", z="x",
)


class ValidationError(ValueError):
    """A single record or submission violates the benchmark contract."""


def is_hanzi(ch: str) -> bool:
    return "\u4e00" <= ch <= "\u9fff"


def require_hanzi(text: str, label: str) -> None:
    if not isinstance(text, str) or not text or not all(is_hanzi(ch) for ch in text):
        raise ValidationError(f"{label} must contain only Chinese characters: {text!r}")


# Reviewed polyphone readings where pypinyin's lazy_pinyin() chooses the wrong
# syllable. Exact full-text matches run before longest-match phrase overrides.
# Use `v` for `ü` (matching yivacy_pinyin's canonical syllable table).
POLYPHONE_PHRASE_OVERRIDES: dict[str, tuple[str, ...]] = {
    "重试": ("chong", "shi"),
    "重构": ("chong", "gou"),
    "重定向": ("chong", "ding", "xiang"),
    "重载": ("chong", "zai"),
    "重连": ("chong", "lian"),
    "重开": ("chong", "kai"),
    "重吸收": ("chong", "xi", "shou"),
    "重结晶": ("chong", "jie", "jing"),
    "重赛": ("chong", "sai"),
    "重置": ("chong", "zhi"),
    "重穿": ("chong", "chuan"),
    "查重": ("cha", "chong"),
    "还款": ("huan", "kuan"),
    "还车": ("huan", "che"),
    "还回来": ("huan", "hui", "lai"),
    "调优": ("tiao", "you"),
    "调大": ("tiao", "da"),
    "调成": ("tiao", "cheng"),
    "调高": ("tiao", "gao"),
    "调低": ("tiao", "di"),
    "调到": ("tiao", "dao"),
    "调蓄": ("tiao", "xu"),
    "调馅": ("tiao", "xian"),
    "调个色": ("tiao", "ge", "se"),
    "联调": ("lian", "tiao"),
    "跨行": ("kua", "hang"),
    "这行代码": ("zhe", "hang", "dai", "ma"),
    "长信": ("chang", "xin"),
    "长图": ("chang", "tu"),
    "长文章": ("chang", "wen", "zhang"),
    "长时间": ("chang", "shi", "jian"),
    "长距离": ("chang", "ju", "li"),
    "太长": ("tai", "chang"),
    "多长": ("duo", "chang"),
    "很长": ("hen", "chang"),
    "盛出": ("cheng", "chu"),
}
POLYPHONE_TEXT_OVERRIDES: dict[str, tuple[str, ...]] = {
    "这月账单要还多少钱": ("zhe", "yue", "zhang", "dan", "yao", "huan", "duo", "shao", "qian"),
    "明天要去图书馆还那本快到期的书": (
        "ming", "tian", "yao", "qu", "tu", "shu", "guan", "huan",
        "na", "ben", "kuai", "dao", "qi", "de", "shu",
    ),
    "飞控算法还要继续调": ("fei", "kong", "suan", "fa", "hai", "yao", "ji", "xu", "tiao"),
    "球鞋鞋带松了要系": ("qiu", "xie", "xie", "dai", "song", "le", "yao", "ji"),
    "米饭在电饭煲里自己盛就行": (
        "mi", "fan", "zai", "dian", "fan", "bao", "li", "zi", "ji", "cheng", "jiu", "xing",
    ),
    "配送改到晚上行吗": ("pei", "song", "gai", "dao", "wan", "shang", "xing", "ma"),
}
_SORTED_POLYPHONE_PHRASES = tuple(sorted(POLYPHONE_PHRASE_OVERRIDES, key=len, reverse=True))


def full_pinyin(text: str, label: str = "text") -> tuple[list[str], str]:
    require_hanzi(text, label)
    if text in POLYPHONE_TEXT_OVERRIDES:
        syllables = list(POLYPHONE_TEXT_OVERRIDES[text])
    else:
        syllables = lazy_pinyin(text, v_to_u=False)
        matched = [False] * len(text)
        for phrase in _SORTED_POLYPHONE_PHRASES:
            override = POLYPHONE_PHRASE_OVERRIDES[phrase]
            start = 0
            while True:
                idx = text.find(phrase, start)
                if idx < 0:
                    break
                end = idx + len(phrase)
                if not any(matched[idx:end]):
                    syllables[idx:end] = override
                    matched[idx:end] = [True] * len(phrase)
                start = idx + 1
    if len(syllables) != len(text) or not all(
        syllable.isascii() and syllable.isalpha() and syllable.islower()
        for syllable in syllables
    ):
        raise ValidationError(f"{label} has non-pinyin characters: {text!r} -> {syllables!r}")
    code = "".join(syllables)
    if len(code) > 64:
        raise ValidationError(f"{label} pinyin code exceeds 64 letters: {text!r} ({len(code)})")
    return syllables, code


def load_presentation_codes(filename: str, value_key: str) -> dict[str, set[str]]:
    mapping: dict[str, set[str]] = defaultdict(set)
    for entry in json.loads((EXTENSIONS / filename).read_text(encoding="utf-8")):
        for code in entry["codes"]:
            mapping[code.lower()].add(entry[value_key])
    return {code: values for code, values in mapping.items()}


PRESENTATION_CODES = {
    "emoji-lookup": load_presentation_codes("emoji.json", "emoji"),
    "symbol-lookup": load_presentation_codes("symbol.json", "symbol"),
}


def variant_code(kind: str, syllables: list[str]) -> str:
    clean = "".join(syllables)
    if kind == "initials":
        code = "".join(syllable[0] for syllable in syllables)
    elif kind == "mixed":
        code = syllables[0] + "".join(syllable[0] for syllable in syllables[1:])
    elif kind == "omission":
        code = clean[1:]
    elif kind == "transpose":
        index = next(
            (i for i, (a, b) in enumerate(zip(clean, clean[1:])) if a != b), None
        )
        if index is None:
            raise ValidationError("cannot transpose a code with no adjacent difference")
        code = clean[:index] + clean[index + 1] + clean[index] + clean[index + 2:]
    elif kind == "neighbor":
        index = next((i for i, ch in enumerate(clean) if ch in "gdrv"), 0)
        code = clean[:index] + ADJACENT[clean[index]] + clean[index + 1:]
    else:
        raise ValidationError(f"unknown variant kind {kind!r}")
    if code == clean or not code or len(code) > 64:
        raise ValidationError(f"variant {kind} produced an invalid code {code!r}")
    return code


def normalize_learning_events(raw: object) -> list[dict]:
    if not isinstance(raw, list) or not raw:
        raise ValidationError("learning_events must be a non-empty list")
    normalized = []
    for index, event in enumerate(raw):
        if not isinstance(event, dict):
            raise ValidationError(f"learning event {index} must be an object")
        text = event.get("text")
        require_hanzi(text, f"learning event {index} text")
        _, derived = full_pinyin(text, f"learning event {index} text")
        code = event.get("code")
        if code is None:
            code = derived
        elif code != derived:
            raise ValidationError(
                f"learning event {index} code {code!r} does not match pinyin {derived!r}"
            )
        item = {"code": code, "text": text}
        repeat = event.get("repeat", 1)
        if not isinstance(repeat, int) or isinstance(repeat, bool) or not 1 <= repeat <= 100:
            raise ValidationError(f"learning event {index} repeat must be in 1..=100")
        if repeat != 1:
            item["repeat"] = repeat
        changed = event.get("changed_default", False)
        if not isinstance(changed, bool):
            raise ValidationError(f"learning event {index} changed_default must be boolean")
        if changed:
            item["changed_default"] = True
        phrase_mode = event.get("phrase_mode", "frequency_only")
        if phrase_mode not in ALLOWED_PHRASE_MODES:
            raise ValidationError(
                f"learning event {index} phrase_mode must be one of {ALLOWED_PHRASE_MODES}"
            )
        if phrase_mode != "frequency_only":
            item["phrase_mode"] = phrase_mode
        previous = event.get("previous_word")
        if previous is not None:
            require_hanzi(previous, f"learning event {index} previous_word")
            item["previous_word"] = previous
        token_path = event.get("token_path")
        if token_path is not None:
            if not isinstance(token_path, list) or not token_path:
                raise ValidationError(f"learning event {index} token_path must be a non-empty list")
            tokens = []
            for token_index, token in enumerate(token_path):
                if not isinstance(token, dict):
                    raise ValidationError(
                        f"learning event {index} token {token_index} must be an object"
                    )
                token_text = token.get("text")
                require_hanzi(token_text, f"learning event {index} token {token_index} text")
                token_code = token.get("code")
                if token_code is None:
                    _, token_code = full_pinyin(
                        token_text, f"learning event {index} token {token_index} text"
                    )
                elif not isinstance(token_code, str) or not 0 < len(token_code.encode("utf-8")) <= 256:
                    raise ValidationError(
                        f"learning event {index} token {token_index} code must be 1..=256 UTF-8 bytes"
                    )
                reading = token.get("reading", [])
                if not isinstance(reading, list) or not all(
                    isinstance(r, str)
                    and 0 < len(r.encode("utf-8")) <= 64
                    and not any(ch.isspace() for ch in r)
                    for r in reading
                ):
                    raise ValidationError(
                        f"learning event {index} token {token_index} reading must be non-empty syllables without whitespace"
                    )
                entry = {"code": token_code, "text": token_text}
                if reading:
                    entry["reading"] = reading
                tokens.append(entry)
            item["token_path"] = tokens
        if phrase_mode == "promote_when_mature" and not has_valid_event_reading(item):
            raise ValidationError(
                f"learning event {index} promote_when_mature requires token_path text and readings matching {text!r}/{code!r}"
            )
        normalized.append(item)
    return normalized


def normalize_before_text(chunks: object) -> list[dict]:
    if not isinstance(chunks, list) or not chunks:
        raise ValidationError("before_text must be a non-empty list of committed chunks")
    steps = []
    for index, chunk in enumerate(chunks):
        require_hanzi(chunk, f"before_text[{index}]")
        _, code = full_pinyin(chunk, f"before_text[{index}]")
        steps.append({"type": "type", "code": code})
        steps.append({"type": "select", "text": chunk, "expected": chunk})
    return steps


def normalize_before_steps(steps: object) -> list[dict]:
    if not isinstance(steps, list) or not steps:
        raise ValidationError("before_steps must be a non-empty list")
    normalized = []
    for index, step in enumerate(steps):
        if not isinstance(step, dict):
            raise ValidationError(f"before_steps[{index}] must be an object")
        kind = step.get("type")
        if kind == "type":
            code = step.get("code")
            if not isinstance(code, str) or not 0 < len(code) <= 64:
                raise ValidationError(f"before_steps[{index}] type requires a 1..=64 code")
            if set(step) != {"type", "code"}:
                raise ValidationError(f"before_steps[{index}] has unexpected fields")
            normalized.append({"type": "type", "code": code})
        elif kind in ("backspace", "reset"):
            if set(step) != {"type"}:
                raise ValidationError(f"before_steps[{index}] {kind} takes no fields")
            normalized.append({"type": kind})
        elif kind == "commit":
            expected = step.get("expected")
            require_hanzi(expected, f"before_steps[{index}] expected")
            if set(step) != {"type", "expected"}:
                raise ValidationError(f"before_steps[{index}] has unexpected fields")
            normalized.append({"type": "commit", "expected": expected})
        elif kind == "select":
            text = step.get("text")
            require_hanzi(text, f"before_steps[{index}] text")
            expected = step.get("expected")
            if expected is not None:
                require_hanzi(expected, f"before_steps[{index}] expected")
            extra = set(step) - {"type", "text", "expected"}
            if extra:
                raise ValidationError(f"before_steps[{index}] has unexpected fields {extra}")
            item = {"type": "select", "text": text}
            if expected is not None:
                item["expected"] = expected
            normalized.append(item)
        elif kind == "literal":
            text = step.get("text")
            if not isinstance(text, str) or not text:
                raise ValidationError(f"before_steps[{index}] literal text must be non-empty")
            if set(step) != {"type", "text"}:
                raise ValidationError(f"before_steps[{index}] has unexpected fields")
            normalized.append({"type": "literal", "text": text})
        else:
            raise ValidationError(f"before_steps[{index}] has unknown type {kind!r}")
    return normalized


def normalize_mechanisms(raw: object) -> list[str]:
    if not isinstance(raw, list) or not raw:
        raise ValidationError("mechanisms must be a non-empty list")
    result = []
    for mechanism in raw:
        if not isinstance(mechanism, str) or mechanism not in ALLOWED_MECHANISMS:
            raise ValidationError(f"unknown mechanism {mechanism!r}")
        if mechanism not in result:
            result.append(mechanism)
    return result


def build_session_steps(raw: dict) -> list[dict]:
    if raw.get("before_steps"):
        if any(
            raw.get(key)
            for key in (
                "before_text",
                "before_punctuation",
                "before_reset",
                "before_backspace",
                "before_partial",
            )
        ):
            raise ValidationError("before_steps cannot be combined with shorthand before fields")
        return normalize_before_steps(raw["before_steps"])

    known = {
        "before_text",
        "before_punctuation",
        "before_reset",
        "before_backspace",
        "before_partial",
    }
    if not any(raw.get(key) for key in known):
        raise ValidationError("session context requires before text, shorthand before fields or before_steps")
    steps: list[dict] = []
    if raw.get("before_text"):
        steps.extend(normalize_before_text(raw["before_text"]))
    if raw.get("before_backspace") is not None:
        chunk = raw["before_backspace"]
        require_hanzi(chunk, "before_backspace")
        _, code = full_pinyin(chunk, "before_backspace")
        if len(code) >= 60:
            raise ValidationError("before_backspace chunk leaves no room for the slip character")
        steps.append({"type": "type", "code": code + "x"})
        steps.append({"type": "backspace"})
        steps.append({"type": "select", "text": chunk, "expected": chunk})
    if raw.get("before_partial") is not None:
        partial = raw["before_partial"]
        if (
            not isinstance(partial, dict)
            or set(partial) != {"first", "rest"}
        ):
            raise ValidationError("before_partial must be an object with first and rest")
        first, rest = partial["first"], partial["rest"]
        require_hanzi(first, "before_partial.first")
        require_hanzi(rest, "before_partial.rest")
        full = first + rest
        _, code = full_pinyin(full, "before_partial")
        steps.append({"type": "type", "code": code})
        steps.append({"type": "select", "text": first})
        steps.append({"type": "commit", "expected": full})
    if raw.get("before_punctuation") is not None:
        punctuation = raw["before_punctuation"]
        if not isinstance(punctuation, str) or not punctuation or all(is_hanzi(ch) for ch in punctuation):
            raise ValidationError("before_punctuation must be non-empty non-Chinese punctuation")
        steps.append({"type": "literal", "text": punctuation})
    if raw.get("before_reset") is not None:
        if raw["before_reset"] is not True:
            raise ValidationError("before_reset must be true when present")
        steps.append({"type": "reset"})
    if not steps:
        raise ValidationError("session context produced no before steps")
    return steps


def minimum_promotion_repeat(text: str) -> int:
    if len(text) <= SHORT_PHRASE_PROMOTION_MAX_CHARS:
        return SHORT_PHRASE_PROMOTION_THRESHOLD
    return LONG_PHRASE_PROMOTION_THRESHOLD


def has_valid_event_reading(event: dict) -> bool:
    tokens = event.get("token_path")
    if not isinstance(tokens, list) or not tokens:
        return False
    reading: list[str] = []
    texts: list[str] = []
    for token in tokens:
        if not isinstance(token, dict):
            return False
        token_code = token.get("code")
        token_text = token.get("text")
        token_reading = token.get("reading")
        if (
            not isinstance(token_code, str)
            or not 0 < len(token_code.encode("utf-8")) <= 256
            or not isinstance(token_text, str)
            or not token_text
            or not isinstance(token_reading, list)
            or not token_reading
            or not all(
                isinstance(part, str)
                and 0 < len(part.encode("utf-8")) <= 64
                and not any(ch.isspace() for ch in part)
                for part in token_reading
            )
        ):
            return False
        reading.extend(token_reading)
        texts.append(token_text)
    return (
        len(reading) <= 256
        and sum(len(part.encode("utf-8")) for part in reading) <= 1024
        and "".join(texts) == event.get("text")
        and "".join(reading) == event.get("code")
    )


def has_mature_promotion_event(code: str, expected: str, events: list[dict]) -> bool:
    required_repeat = minimum_promotion_repeat(expected)
    return any(
        event.get("phrase_mode") == "promote_when_mature"
        and event.get("code") == code
        and event.get("text") == expected
        and event.get("repeat", 1) >= required_repeat
        and has_valid_event_reading(event)
        for event in events
    )


def normalize_composition(raw: dict) -> dict:
    scenario = raw.get("scenario")
    if scenario not in COMPOSITION_QUOTAS:
        raise ValidationError(f"unknown composition scenario {scenario!r}")
    split = raw.get("split")
    if split not in SPLITS:
        raise ValidationError(f"split must be one of {SPLITS}")
    domain = raw.get("domain")
    if domain not in DOMAINS:
        raise ValidationError(f"unknown domain {domain!r}")
    mechanisms = normalize_mechanisms(raw.get("mechanisms"))
    if "phrase-promotion" in mechanisms and scenario != "personalization":
        raise ValidationError("phrase-promotion requires personalization")
    if "bigram-contrast" in mechanisms and "bigram-context" not in mechanisms:
        raise ValidationError("bigram-contrast requires bigram-context")
    context_source = raw.get("context_source")
    if context_source not in ("none", "session", "host"):
        raise ValidationError("context_source must be none, session or host")
    expected = raw.get("expected")
    if not isinstance(expected, str) or not expected.strip():
        raise ValidationError("expected must be a non-empty string")
    code = raw.get("code")
    if code is not None:
        if not isinstance(code, str) or not 0 < len(code) <= 64:
            raise ValidationError("code must be a 1..=64 character string")

    record = {
        "split": split,
        "kind": "composition",
        "scenario": scenario,
        "domain": domain,
        "mechanisms": mechanisms,
        "expected": expected,
        "context_source": context_source,
    }

    if scenario == "extension":
        if context_source != "none":
            raise ValidationError("extension cases must not carry context")
        if not code:
            raise ValidationError("extension cases require an explicit code")
        extension_kinds = [m for m in mechanisms if m in EXTENSION_KINDS]
        if len(extension_kinds) != 1:
            raise ValidationError("extension cases require exactly one extension mechanism")
        kind = extension_kinds[0]
        if raw.get("before_text") or raw.get("before_steps") or raw.get("context"):
            raise ValidationError("extension cases must not define context or before steps")
        if kind in PRESENTATION_CODES:
            if expected not in PRESENTATION_CODES[kind].get(code, set()):
                raise ValidationError(
                    f"{kind} resource maps {code!r} to {sorted(PRESENTATION_CODES[kind].get(code, set()))}, not {expected!r}"
                )
        elif kind == "number-mode":
            if not code.startswith("uusz") or len(code) <= 4:
                raise ValidationError("number-mode code must start with uusz and carry a query")
            if not re.fullmatch(r"[a-z0-9.'\-]+", code):
                raise ValidationError("number-mode code has unsupported characters")
        elif kind == "time-mode":
            if not (code.startswith("uusj") or code.startswith("uurq")) or len(code) <= 4:
                raise ValidationError("time-mode code must start with uusj or uurq and carry a query")
            if not re.fullmatch(r"[a-z0-9]+", code):
                raise ValidationError("time-mode code must use lowercase ascii letters or digits")
        record.update({"code": code, "expected": expected})
        if raw.get("learning_events"):
            raise ValidationError("extension cases must not declare learning events")
        if raw.get("pair") or raw.get("group"):
            raise ValidationError("extension cases must not use pair or group labels")
        return record

    # Library-backed composition scenarios derive their standard full-spelling code.
    if not all(is_hanzi(ch) for ch in expected):
        raise ValidationError(f"{scenario} expected text must contain only Chinese characters")
    minimum, maximum = TARGET_LENGTHS[scenario]
    if not minimum <= len(expected) <= maximum:
        raise ValidationError(
            f"{scenario} expected length {len(expected)} is outside {minimum}..={maximum}"
        )
    syllables, derived = full_pinyin(expected, f"{scenario} expected")
    shorthand_fields = ("before_punctuation", "before_reset", "before_backspace", "before_partial")
    if context_source == "none":
        if raw.get("context") or raw.get("before_text") or raw.get("before_steps") or any(
            raw.get(field) for field in shorthand_fields
        ):
            raise ValidationError(f"{scenario} with context_source none must not define context")
    elif context_source == "session":
        if raw.get("context"):
            raise ValidationError("session context must use before fields, not context")
        if scenario != "session" and any(raw.get(field) for field in shorthand_fields):
            raise ValidationError(
                "before_punctuation/before_reset/before_backspace/before_partial are only for session scenarios"
            )
        if raw.get("before_text") and raw.get("before_steps"):
            raise ValidationError("use before_text or before_steps, not both")
        if not any(
            raw.get(field)
            for field in ("before_text", "before_steps", *shorthand_fields)
        ):
            raise ValidationError("session context requires before_text or before_steps")
    else:
        context = raw.get("context")
        if not isinstance(context, str) or not context.strip():
            raise ValidationError("host context requires a non-empty context string")
        if (
            raw.get("before_text")
            or raw.get("before_steps")
            or any(raw.get(field) for field in shorthand_fields)
        ):
            raise ValidationError("host context must not also define session before steps")

    if scenario in CONTEXT_SCENARIOS:
        if context_source not in ("session", "host"):
            raise ValidationError(f"{scenario} requires session or host context")
        if not any(m in CONTEXT_MECHANISMS for m in mechanisms):
            raise ValidationError(f"{scenario} requires a context mechanism tag")
        if context_source == "host" and "host-context" not in mechanisms:
            mechanisms = mechanisms + ["host-context"]
            record["mechanisms"] = mechanisms
        if context_source == "session" and "session-context" not in mechanisms:
            mechanisms = mechanisms + ["session-context"]
            record["mechanisms"] = mechanisms
    elif scenario in NO_CONTEXT_SCENARIOS:
        if context_source != "none":
            raise ValidationError(f"{scenario} requires context_source none")
        if not any(m in NO_CONTEXT_MECHANISMS for m in mechanisms):
            raise ValidationError(f"{scenario} requires a no-context mechanism tag")
        if any(m in {"context-pair", "rerank-contextual", "rerank-long", "gram"} for m in mechanisms):
            raise ValidationError(f"{scenario} cannot use context mechanisms")
    elif scenario == "variant-correction":
        if context_source != "none":
            raise ValidationError("variant-correction requires context_source none")
        if not (any(m in VARIANT_KINDS for m in mechanisms) or "control" in mechanisms):
            raise ValidationError("variant-correction requires control or a variant mechanism")
        if len(syllables) < 2:
            raise ValidationError("variant-correction target needs at least two syllables")
    elif scenario == "session":
        if context_source != "session":
            raise ValidationError("session cases require session context")
        kinds = [m for m in mechanisms if m in SESSION_KINDS]
        if len(kinds) != 1:
            raise ValidationError("session cases require exactly one session mechanism")
        if raw.get("learning_events"):
            raise ValidationError("session cases must not declare learning events")
    elif scenario == "personalization":
        if not any(m in PERSONALIZATION_KINDS for m in mechanisms):
            raise ValidationError("personalization requires a learning mechanism")
        if "bigram-context" in mechanisms:
            if context_source != "session":
                raise ValidationError("bigram-context personalization requires context_source session")
            if "phrase-promotion" in mechanisms or "frequency-learning" in mechanisms:
                raise ValidationError("bigram-context cannot be combined with other personalization kinds")
            if not raw.get("learning_events"):
                raise ValidationError("bigram-context personalization requires learning_events")
            events = normalize_learning_events(raw["learning_events"])
            if not any(event.get("previous_word") for event in events):
                raise ValidationError(
                    "bigram-context personalization requires a learning event with previous_word"
                )
            record["learning_events"] = events
        else:
            if context_source != "none":
                raise ValidationError("personalization requires context_source none")
            if any(
                raw.get(field)
                for field in (
                    "context",
                    "before_text",
                    "before_steps",
                    "before_punctuation",
                    "before_reset",
                    "before_backspace",
                    "before_partial",
                )
            ):
                raise ValidationError("personalization cases must not define context")
            if "phrase-promotion" in mechanisms:
                if "frequency-learning" in mechanisms:
                    raise ValidationError("phrase-promotion cannot be combined with frequency-learning")
                if len(expected) > MAX_AUTO_LEARN_CHARS:
                    raise ValidationError(
                        f"phrase-promotion target exceeds auto-learning limit ({MAX_AUTO_LEARN_CHARS})"
                    )
                if not raw.get("learning_events"):
                    raise ValidationError("phrase-promotion requires learning_events")
                events = normalize_learning_events(raw["learning_events"])
                if not has_mature_promotion_event(derived, expected, events):
                    raise ValidationError(
                        "phrase-promotion requires a mature promote_when_mature event with matching token_path reading"
                    )
                record["learning_events"] = events
            elif not raw.get("learning_events"):
                raise ValidationError("personalization cases require learning_events")
            else:
                record["learning_events"] = normalize_learning_events(raw["learning_events"])

    if scenario == "variant-correction":
        group_record = raw.get("code")
        if "control" in mechanisms:
            if group_record is not None and group_record != derived:
                raise ValidationError("variant control code must equal full pinyin")
        else:
            kind = next(m for m in mechanisms if m in VARIANT_KINDS)
            expected_code = variant_code(kind, syllables)
            if group_record is not None and group_record != expected_code:
                raise ValidationError(
                    f"variant {kind} code {group_record!r} does not match expected {expected_code!r}"
                )
            group_record = expected_code
        record["code"] = derived if "control" in mechanisms else group_record
    else:
        if code is not None and code != derived:
            raise ValidationError(
                f"explicit code {code!r} does not match derived full pinyin {derived!r}"
            )
        record["code"] = derived

    if raw.get("pair") is not None:
        if not isinstance(raw["pair"], str) or not raw["pair"]:
            raise ValidationError("pair label must be a non-empty string")
        record["_pair_local"] = raw["pair"]
    if raw.get("group") is not None:
        if not isinstance(raw["group"], str) or not raw["group"]:
            raise ValidationError("group label must be a non-empty string")
        record["_group_local"] = raw["group"]

    if context_source == "session":
        steps = build_session_steps(raw)
        if scenario == "session":
            session_kind = next(m for m in mechanisms if m in SESSION_KINDS)
            has_literal = any(step["type"] == "literal" for step in steps)
            has_reset = any(step["type"] == "reset" for step in steps)
            has_backspace = any(step["type"] == "backspace" for step in steps)
            has_partial = any(
                step["type"] == "select" and "expected" not in step for step in steps
            )
            expected_step = {
                "partial-selection": has_partial,
                "backspace": has_backspace,
                "punctuation": has_literal,
                "reset": has_reset,
                "continuous": True,
            }[session_kind]
            if not expected_step:
                raise ValidationError(
                    f"session kind {session_kind!r} requires the matching before step pattern"
                )
        record["before"] = steps
    elif context_source == "host":
        record["context"] = raw["context"]
        record["context_kind"] = "host"

    if raw.get("learning_events") and scenario != "personalization":
        record["learning_events"] = normalize_learning_events(raw["learning_events"])
    if "pair" in raw and scenario not in CONTEXT_SCENARIOS:
        raise ValidationError("pair labels are only valid on context scenarios")
    if "group" in raw and scenario != "variant-correction":
        raise ValidationError("group labels are only valid on variant-correction")
    if scenario in CONTEXT_SCENARIOS and "context-pair" in mechanisms and "pair" not in raw:
        raise ValidationError("context-pair mechanism requires a pair label")
    if scenario == "variant-correction" and "group" not in raw:
        raise ValidationError("variant-correction requires a group label")

    for optional in ("scene", "note"):
        if raw.get(optional) is not None:
            if not isinstance(raw[optional], str):
                raise ValidationError(f"{optional} must be a string")
            record[optional] = raw[optional]
    return record


def validate_prediction_bigrams(events: list[dict], left_context: str, expected: str) -> None:
    # The overlay uses the longest matching suffix, including within-commit transitions.
    matches = set()
    targets = set()
    for event in events:
        previous = event.get("previous_word")
        for index, token in enumerate(event.get("token_path") or [event]):
            if previous and len(previous) <= 32 and left_context.endswith(previous):
                matches.add(previous)
                if index == 0 and event["text"] == token["text"] == expected:
                    targets.add(previous)
            previous = token["text"]
    if not matches or max(matches, key=len) not in targets:
        raise ValidationError(
            "learned/fusion prediction requires a bigram from the longest matching context suffix to expected"
        )


def normalize_prediction(raw: dict) -> dict:
    scenario = raw.get("scenario")
    if scenario not in PREDICTION_SCENARIOS:
        raise ValidationError(f"unknown prediction scenario {scenario!r}")
    split = raw.get("split")
    if split not in SPLITS:
        raise ValidationError(f"split must be one of {SPLITS}")
    domain = raw.get("domain")
    if domain not in DOMAINS:
        raise ValidationError(f"unknown domain {domain!r}")
    mechanisms = normalize_mechanisms(raw.get("mechanisms"))
    mode, mechanism = PREDICTION_SCENARIOS[scenario]
    if "mode" in raw and raw["mode"] != mode:
        raise ValidationError(f"{scenario} must use mode {mode!r}")
    if mechanism not in mechanisms:
        raise ValidationError(f"{scenario} requires mechanism {mechanism!r}")
    allowed = {"neural", "learned-bigram", "fusion"}
    if any(m not in allowed for m in mechanisms):
        raise ValidationError("prediction mechanisms must be neural, learned-bigram or fusion")
    left_context = raw.get("left_context")
    if not isinstance(left_context, str) or not left_context.strip():
        raise ValidationError("left_context must be a non-empty string")
    expected = raw.get("expected")
    if not isinstance(expected, str) or not expected.strip():
        raise ValidationError("prediction expected must be a non-empty string")
    if len(expected) > 8:
        raise ValidationError("prediction expected must be at most 8 characters")
    require_hanzi(expected, "prediction expected")
    if scenario == "prediction-character" and len(expected) != 1:
        raise ValidationError("prediction-character expected must be one Chinese character")
    top_k = raw.get("top_k", 5)
    if not isinstance(top_k, int) or isinstance(top_k, bool) or not 1 <= top_k <= 32:
        raise ValidationError("top_k must be in 1..=32")
    record = {
        "split": split,
        "kind": "prediction",
        "scenario": scenario,
        "domain": domain,
        "mechanisms": mechanisms,
        "mode": mode,
        "left_context": left_context,
        "expected": expected,
        "top_k": top_k,
    }
    events = raw.get("learning_events")
    if mode == "neural":
        if events:
            raise ValidationError("prediction-character must not declare learning events")
    else:
        normalized = normalize_learning_events(events)
        validate_prediction_bigrams(normalized, left_context, expected)
        record["learning_events"] = normalized
    for optional in ("scene", "note"):
        if raw.get(optional) is not None:
            if not isinstance(raw[optional], str):
                raise ValidationError(f"{optional} must be a string")
            record[optional] = raw[optional]
    return record


def load_source() -> list[dict]:
    if not SOURCE.exists():
        return []
    records = []
    for line_number, line in enumerate(SOURCE.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip():
            continue
        try:
            records.append(json.loads(line))
        except json.JSONDecodeError as error:
            raise ValidationError(f"source line {line_number}: {error}") from error
    return records


def save_source(records: list[dict]) -> None:
    payload = "".join(
        json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n"
        for record in records
    )
    SOURCE.write_text(payload, encoding="utf-8", newline="\n")


def scenario_totals(records: list[dict]) -> Counter:
    return Counter((record["split"], record["scenario"]) for record in records)


def remaining_quota(records: list[dict]) -> dict[tuple[str, str], int]:
    totals = scenario_totals(records)
    remaining = {}
    for scenario, quotas in QUOTAS.items():
        for split, quota in zip(SPLITS, quotas):
            remaining[(split, scenario)] = quota - totals.get((split, scenario), 0)
    return remaining


def setup_signature(record: dict) -> str:
    if record.get("kind") == "prediction":
        return json.dumps(
            {
                "left_context": record["left_context"],
                "mode": record["mode"],
                "learning_events": record.get("learning_events", []),
            },
            ensure_ascii=False,
            sort_keys=True,
        )
    payload = {}
    for key in ("context", "context_kind", "before", "learning_events"):
        if record.get(key):
            payload[key] = record[key]
    return json.dumps(payload, ensure_ascii=False, sort_keys=True)


def record_identity(record: dict) -> tuple:
    if record["kind"] == "composition":
        return (
            "composition",
            record["code"],
            record["expected"],
            setup_signature(record),
        )
    return (
        "prediction",
        record["left_context"],
        record["expected"],
        setup_signature(record),
    )


def expected_repeat_limit(scenario: str) -> int:
    if scenario in NO_CONTEXT_SCENARIOS:
        return 1
    if scenario in CONTEXT_SCENARIOS:
        return 10 if scenario.endswith("character") else 4
    return 4


def check_uniqueness(existing: list[dict], new_records: list[dict]) -> None:
    identities = {record_identity(record): record.get("id") for record in existing}
    counts = Counter(
        (record["split"], record["scenario"], record["expected"])
        for record in existing
        if record["kind"] == "composition"
    )
    for index, record in enumerate(new_records):
        identity = record_identity(record)
        if identity in identities:
            raise ValidationError(
                f"record {index} duplicates existing session {identities[identity]!r}"
            )
        identities[identity] = record.get("id")
        if record["kind"] == "composition":
            key = (record["split"], record["scenario"], record["expected"])
            counts[key] += 1
            limit = expected_repeat_limit(record["scenario"])
            if counts[key] > limit:
                raise ValidationError(
                    f"record {index} repeats target {record['expected']!r} {counts[key]} times "
                    f"in {record['split']}/{record['scenario']} (limit {limit})"
                )


def composition_fixture(record: dict) -> dict:
    fixture = {
        "id": record["id"],
        "tag": record["scenario"],
        "domain": record["domain"],
        "mechanisms": record["mechanisms"],
        "code": record["code"],
        "expected": record["expected"],
    }
    for key in ("context", "context_kind", "before", "learning_events", "pair"):
        if record.get(key):
            fixture[key] = record[key]
    return fixture


def prediction_fixture(record: dict) -> dict:
    fixture = {
        "id": record["id"],
        "tag": record["scenario"],
        "domain": record["domain"],
        "mechanisms": record["mechanisms"],
        "mode": record["mode"],
        "left_context": record["left_context"],
        "expected": record["expected"],
        "top_k": record["top_k"],
    }
    if record.get("learning_events"):
        fixture["learning_events"] = record["learning_events"]
    return fixture


def allocate_id(records: list[dict], split: str, kind: str) -> str:
    prefix = "reg" if split == "regression" else "cal"
    marker = "c" if kind == "composition" else "p"
    used = {record["id"] for record in records}
    number = 1
    while True:
        candidate = f"{prefix}-{marker}-{number:04d}"
        if candidate not in used:
            return candidate
        number += 1


def validate_batch(records: list[dict]) -> tuple[dict, dict]:
    """Validate normalized records, resolve local pair/group labels, assign IDs."""
    pairs: dict[str, list[dict]] = defaultdict(list)
    groups: dict[str, list[dict]] = defaultdict(list)
    for record in records:
        if "_pair_local" in record:
            pairs[record["_pair_local"]].append(record)
        if "_group_local" in record:
            groups[record["_group_local"]].append(record)

    global_pairs = {}
    global_groups = {}
    for label, members in pairs.items():
        if len(members) != 2:
            raise ValidationError(f"local pair {label!r} must contain exactly two records")
        left, right = members
        if left["split"] != right["split"] or left["scenario"] != right["scenario"]:
            raise ValidationError(f"pair {label!r} sides must share split and scenario")
        if left["code"] != right["code"]:
            raise ValidationError(
                f"pair {label!r} sides must share the same pinyin code "
                f"({left['code']!r} != {right['code']!r})"
            )
        if left["expected"] == right["expected"]:
            raise ValidationError(f"pair {label!r} sides must have different targets")
        if left["context_source"] not in ("session", "host") or right[
            "context_source"
        ] not in ("session", "host"):
            raise ValidationError(f"pair {label!r} sides require context")
        if setup_signature(left) == setup_signature(right):
            raise ValidationError(f"pair {label!r} sides must have different context")
        if "context-pair" not in left["mechanisms"] or "context-pair" not in right["mechanisms"]:
            raise ValidationError(f"pair {label!r} sides require mechanism context-pair")
        global_pairs[label] = (left, right)

    for label, members in groups.items():
        if len(members) != 2:
            raise ValidationError(f"local group {label!r} must contain exactly two records")
        left, right = members
        if left["split"] != right["split"] or left["scenario"] != right["scenario"]:
            raise ValidationError(f"group {label!r} records must share split and scenario")
        if left["expected"] != right["expected"]:
            raise ValidationError(f"group {label!r} records must share the same target")
        if left["scenario"] != "variant-correction":
            raise ValidationError(f"group {label!r} is only supported for variant-correction")
        controls = [record for record in members if "control" in record["mechanisms"]]
        variants = [
            record for record in members if any(m in VARIANT_KINDS for m in record["mechanisms"])
        ]
        if len(controls) != 1 or len(variants) != 1:
            raise ValidationError(
                f"group {label!r} requires one control record and one variant record"
            )
        control, variant = controls[0], variants[0]
        if len([m for m in variant["mechanisms"] if m in VARIANT_KINDS]) != 1:
            raise ValidationError(f"group {label!r} variant must name exactly one variant kind")
        if control["code"] == variant["code"]:
            raise ValidationError(f"group {label!r} variant code must differ from control")
        global_groups[label] = (control, variant)

    return global_pairs, global_groups


def cmd_submit(args: argparse.Namespace) -> int:
    text = sys.stdin.read() if args.path == "-" else Path(args.path).read_text(encoding="utf-8")
    stripped = text.strip()
    if not stripped:
        raise ValidationError("submission is empty")
    if stripped.startswith("["):
        raw_records = json.loads(stripped)
    elif stripped.startswith("{"):
        try:
            raw_records = [json.loads(stripped)]
        except json.JSONDecodeError:
            raw_records = [json.loads(line) for line in stripped.splitlines() if line.strip()]
    else:
        raw_records = [json.loads(line) for line in stripped.splitlines() if line.strip()]
    if not isinstance(raw_records, list) or not raw_records:
        raise ValidationError("submission must contain one or more records")

    normalized = []
    for index, raw in enumerate(raw_records):
        if not isinstance(raw, dict):
            raise ValidationError(f"record {index} must be an object")
        kind = raw.get("kind")
        try:
            if kind == "composition":
                normalized.append(normalize_composition(raw))
            elif kind == "prediction":
                normalized.append(normalize_prediction(raw))
            else:
                raise ValidationError("kind must be composition or prediction")
        except ValidationError as error:
            raise ValidationError(f"record {index}: {error}") from error

    pairs, groups = validate_batch(normalized)
    existing = load_source()
    check_uniqueness(existing, normalized)
    totals = scenario_totals(existing)
    added = Counter((record["split"], record["scenario"]) for record in normalized)
    for (split, scenario), count in added.items():
        quota = dict(zip(SPLITS, QUOTAS[scenario]))[split]
        have = totals.get((split, scenario), 0)
        if have + count > quota:
            raise ValidationError(
                f"{split}/{scenario} would exceed quota {quota} ({have} + {count})"
            )

    used_pairs = {record["pair"] for record in existing if record.get("pair")}
    used_groups = {record["group"] for record in existing if record.get("group")}

    def next_suffix(used: set[str], prefix: str) -> int:
        highest = 0
        for label in used:
            if label.startswith(prefix):
                tail = label[len(prefix) :]
                if tail.isdigit():
                    highest = max(highest, int(tail))
        return highest + 1

    next_pair = next_suffix(used_pairs, "pair-")
    next_group = next_suffix(used_groups, "group-")
    pair_ids = {}
    for local in pairs:
        candidate_id = f"pair-{next_pair:05d}"
        while candidate_id in used_pairs:
            next_pair += 1
            candidate_id = f"pair-{next_pair:05d}"
        pair_ids[local] = candidate_id
        used_pairs.add(candidate_id)
        next_pair += 1
    group_ids = {}
    for local in groups:
        candidate_id = f"group-{next_group:05d}"
        while candidate_id in used_groups:
            next_group += 1
            candidate_id = f"group-{next_group:05d}"
        group_ids[local] = candidate_id
        used_groups.add(candidate_id)
        next_group += 1

    accepted = []
    for record in normalized:
        stored = dict(record)
        local_pair = stored.pop("_pair_local", None)
        local_group = stored.pop("_group_local", None)
        if local_pair is not None:
            stored["pair"] = pair_ids[local_pair]
        if local_group is not None:
            stored["group"] = group_ids[local_group]
        stored["id"] = allocate_id(existing + accepted, stored["split"], stored["kind"])
        # Canonical field order keeps the source file easy to scan.
        ordered = {
            "id": stored["id"],
            "split": stored["split"],
            "kind": stored["kind"],
            "scenario": stored["scenario"],
            "domain": stored["domain"],
            "mechanisms": stored["mechanisms"],
        }
        for key in (
            "expected",
            "code",
            "mode",
            "left_context",
            "top_k",
            "context_source",
            "context",
            "context_kind",
            "before",
            "learning_events",
            "pair",
            "group",
            "scene",
            "note",
        ):
            if key in stored:
                ordered[key] = stored[key]
        accepted.append(ordered)

    if args.dry_run:
        print(json.dumps({"accepted": len(accepted), "dry_run": True}, ensure_ascii=False))
        for record in accepted:
            print(json.dumps(record, ensure_ascii=False))
        return 0

    existing.extend(accepted)
    save_source(existing)
    print(f"accepted {len(accepted)} record(s): {accepted[0]['id']} .. {accepted[-1]['id']}")
    return 0


def pick_domain(records: list[dict], forced: str | None, sequence: int) -> str:
    if forced:
        return forced
    index = (sum(scenario_totals(records).values()) + sequence) % len(DOMAIN_ROTATION)
    return DOMAIN_ROTATION[index]


def build_brief(
    records: list[dict],
    split: str,
    scenario: str,
    domain: str,
    ordinal: int,
    sequence: int,
) -> dict:
    kind = "prediction" if scenario in PREDICTION_SCENARIOS else "composition"
    hint_lookup = SCENE_HINTS[domain]
    remaining = QUOTAS[scenario][SPLITS.index(split)] - ordinal
    brief = {
        "brief": sequence + 1,
        "split": split,
        "kind": kind,
        "scenario": scenario,
        "domain": domain,
        "scene_hint": hint_lookup[ordinal % len(hint_lookup)],
        "records_remaining": remaining,
    }
    requirements: dict = {"output_records": 1}
    if scenario in PREDICTION_SCENARIOS:
        mode, mechanism = PREDICTION_SCENARIOS[scenario]
        requirements.update(
            {
                "mode": mode,
                "mechanisms": [mechanism],
                "left_context": "non-empty realistic text before the caret",
                "expected": "next character (or learned word) a real user would want at the top",
                "top_k": 5,
                "learning_events": "required for learned/fusion: bigram event text=expected, previous_word=preceding word",
            }
        )
        if scenario == "prediction-character":
            requirements["expected"] = "single Chinese character (neural next-character prediction)"
    elif scenario in CONTEXT_SCENARIOS:
        pair = ((ordinal // 2) % 2 == 0) if remaining >= 2 else False
        context_source = "host" if ((ordinal // 2) % 3 == 0) else "session"
        minimum, maximum = TARGET_LENGTHS[scenario]
        requirements.update(
            {
                "target_chars": [minimum, maximum],
                "full_pinyin": True,
                "context_source": context_source,
                "pair": pair,
                "output_records": 2 if pair else 1,
                "mechanisms_suggested": (
                    ["context-pair", "rerank-contextual" if scenario.endswith("character") or scenario.endswith("word") else "rerank-long"]
                    + (["gram"] if ordinal % 4 == 0 else [])
                ),
                "notes": (
                    "pair: both sides share one pinyin code, have different natural contexts and different homophone targets; "
                    "submit both records together with the same local pair label; "
                    "pair is optional if no natural homophone pair fits, otherwise write one natural continuation"
                    if pair
                    else "single natural continuation; no pair label"
                ),
            }
        )
        if context_source == "host":
            requirements["context"] = "surrounding prefix before the caret (no before steps)"
        else:
            requirements["before_text"] = "or before_steps; realistic committed context ending right before the target"
    elif scenario in NO_CONTEXT_SCENARIOS:
        minimum, maximum = TARGET_LENGTHS[scenario]
        requirements.update(
            {
                "target_chars": [minimum, maximum],
                "full_pinyin": True,
                "context_source": "none",
                "mechanisms_suggested": ["base", "polyphone" if "character" in scenario else "segmentation"],
            }
        )
    elif scenario == "variant-correction":
        variant = VARIANT_KINDS[(ordinal // 2) % len(VARIANT_KINDS)]
        requirements.update(
            {
                "target_chars": [2, 4],
                "full_pinyin": True,
                "context_source": "none",
                "output_records": 2,
                "group": True,
                "variant": variant,
                "mechanisms_suggested": ["control", variant],
                "notes": "submit control (full pinyin) and variant records together with one local group label; codes are derived automatically",
            }
        )
    elif scenario == "session":
        session_kind = SESSION_KINDS[ordinal % len(SESSION_KINDS)]
        shorthand = {
            "partial-selection": {"before_partial": {"first": "前段", "rest": "后段"}},
            "backspace": {"before_backspace": "想输入但多敲一个字母的词"},
            "punctuation": {"before_punctuation": "。"},
            "reset": {"before_reset": True},
            "continuous": {"before_text": ["上一句或上一段已提交内容"]},
        }[session_kind]
        requirements.update(
            {
                "target_chars": [2, 12],
                "full_pinyin": True,
                "context_source": "session",
                "mechanisms_suggested": [session_kind],
                "before": shorthand,
                "notes": "use before_text/before_backspace/before_partial/before_punctuation/before_reset shorthand; explicit before_steps also accepted",
            }
        )
    elif scenario == "personalization":
        kind_cycle = PERSONALIZATION_KINDS[ordinal % len(PERSONALIZATION_KINDS)]
        requirements.update(
            {
                "target_chars": [2, 6 if kind_cycle == "phrase-promotion" else 8],
                "full_pinyin": True,
                "context_source": "session" if kind_cycle == "bigram-context" else "none",
                "mechanisms_suggested": [kind_cycle],
            }
        )
        if kind_cycle == "phrase-promotion":
            requirements["learning_events"] = (
                "include a mature phrase_mode=promote_when_mature event matching expected/code with token_path readings"
            )
        elif kind_cycle == "bigram-context":
            requirements["before_text"] = "committed previous_word (or a different word for contrast controls)"
            requirements["learning_events"] = "non-empty; include bigram event(s) with previous_word"
        else:
            requirements["learning_events"] = "non-empty; seed history with code/text/repeat/changed_default/previous_word"
    elif scenario == "extension":
        cycle = ("emoji-lookup", "emoji-lookup", "emoji-lookup", "symbol-lookup", "symbol-lookup", "number-mode", "number-mode", "number-mode", "number-mode", "time-mode")[ordinal % 10]
        requirements.update(
            {
                "context_source": "none",
                "mechanisms_suggested": [cycle],
                "code": "explicit code required (emoji/symbol lookup key, uusz query, or uusj/uurq query)",
                "notes": (
                    "fixed evaluation clock: 2026-12-22 10:30:00 +08:00 (Tuesday); "
                    "time selector is uusj or uurq followed by query keywords such as d/date/zh/w/t"
                    if cycle == "time-mode"
                    else "expected must match the built-in extension resource"
                ),
            }
        )
    brief["requirements"] = requirements
    return brief


def cmd_next(args: argparse.Namespace) -> int:
    records = load_source()
    remaining = remaining_quota(records)
    if args.scenario:
        scenarios = [args.scenario]
    else:
        scenarios = [name for name in QUOTAS if remaining.get((args.split, name), 0) > 0]
    if not any(remaining.get((args.split, name), 0) > 0 for name in scenarios):
        raise ValidationError(f"no remaining {args.split} quota for the requested scenarios")
    briefs = []
    for index in range(args.count):
        scenario = None
        brief = None
        for name in scenarios:
            available = remaining.get((args.split, name), 0) - sum(
                item["requirements"].get("output_records", 1)
                for item in briefs
                if item["split"] == args.split and item["scenario"] == name
            )
            if available <= 0:
                continue
            ordinal = scenario_totals(records).get((args.split, name), 0) + sum(
                item["requirements"].get("output_records", 1)
                for item in briefs
                if item["split"] == args.split and item["scenario"] == name
            )
            domain = pick_domain(records, args.domain, len(briefs) + args.seed)
            brief = build_brief(records, args.split, name, domain, ordinal, index + args.seed)
            if brief["requirements"].get("output_records", 1) > available:
                if brief["requirements"].get("group"):
                    continue
                brief["requirements"]["output_records"] = 1
                brief["requirements"]["pair"] = False
            scenario = name
            break
        if brief is None:
            if args.count == 1:
                raise ValidationError(f"no remaining {args.split} quota for the requested scenarios")
            break
        briefs.append(brief)
    if not briefs:
        raise ValidationError("no briefs generated")
    if args.out:
        Path(args.out).write_text(
            json.dumps(briefs if len(briefs) > 1 else briefs[0], ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        print(f"wrote {len(briefs)} brief(s) to {args.out}")
    elif len(briefs) == 1:
        print(json.dumps(briefs[0], ensure_ascii=False, indent=2))
    else:
        print(json.dumps(briefs, ensure_ascii=False, indent=2))
    return 0


def cmd_status(args: argparse.Namespace) -> int:
    records = load_source()
    totals = scenario_totals(records)
    kinds = Counter(record.get("kind") for record in records)
    print(f"source: {SOURCE}")
    print(f"records: {len(records)} (composition={kinds.get('composition', 0)}, prediction={kinds.get('prediction', 0)})")
    print("scenario quotas:")
    for scenario, quotas in QUOTAS.items():
        cells = []
        for split, quota in zip(SPLITS, quotas):
            have = totals.get((split, scenario), 0)
            marker = "ok" if have == quota else ("OVER" if have > quota else f"need {quota - have}")
            cells.append(f"{split}={have}/{quota} ({marker})")
        print(f"  {scenario:24} " + "  ".join(cells))
    domains = Counter(record.get("domain") for record in records)
    print("domains:", ", ".join(f"{name}={domains.get(name, 0)}" for name in DOMAINS))
    pairs = Counter(record.get("pair") for record in records if record.get("pair"))
    groups = Counter(record.get("group") for record in records if record.get("group"))
    print(f"pairs={len(pairs)} (complete={sum(1 for n in pairs.values() if n == 2)}) groups={len(groups)} (complete={sum(1 for n in groups.values() if n == 2)})")
    return 0


def collect_pairs_and_groups(records: list[dict]) -> None:
    pair_members: dict[str, list[dict]] = defaultdict(list)
    group_members: dict[str, list[dict]] = defaultdict(list)
    for record in records:
        if record.get("pair"):
            pair_members[record["pair"]].append(record)
        if record.get("group"):
            group_members[record["group"]].append(record)
    for label, members in pair_members.items():
        if len(members) != 2:
            raise ValidationError(f"pair {label!r} must contain exactly two records in source")
        left, right = members
        if left["split"] != right["split"] or left["scenario"] != right["scenario"]:
            raise ValidationError(f"pair {label!r} sides must share split and scenario")
        if left["code"] != right["code"]:
            raise ValidationError(f"pair {label!r} sides must share the same code")
        if left["expected"] == right["expected"]:
            raise ValidationError(f"pair {label!r} sides must have different targets")
        if left.get("context_source") not in ("session", "host") or right.get(
            "context_source"
        ) not in ("session", "host"):
            raise ValidationError(f"pair {label!r} sides require context")
        if setup_signature(left) == setup_signature(right):
            raise ValidationError(f"pair {label!r} sides must have different context")
        if "context-pair" not in left["mechanisms"] or "context-pair" not in right["mechanisms"]:
            raise ValidationError(f"pair {label!r} sides require mechanism context-pair")
    for label, members in group_members.items():
        if len(members) != 2:
            raise ValidationError(f"group {label!r} must contain exactly two records in source")
        left, right = members
        if left["split"] != right["split"] or left["scenario"] != right["scenario"]:
            raise ValidationError(f"group {label!r} records must share split and scenario")
        if left["expected"] != right["expected"]:
            raise ValidationError(f"group {label!r} records must share the same target")
        if left["scenario"] != "variant-correction":
            raise ValidationError(f"group {label!r} is only supported for variant-correction")
        controls = [record for record in members if "control" in record["mechanisms"]]
        variants = [
            record for record in members if any(m in VARIANT_KINDS for m in record["mechanisms"])
        ]
        if len(controls) != 1 or len(variants) != 1:
            raise ValidationError(
                f"group {label!r} requires one control record and one variant record"
            )
        if controls[0]["code"] == variants[0]["code"]:
            raise ValidationError(f"group {label!r} variant code must differ from control")


def validate_full_source(records: list[dict]) -> None:
    if not records:
        raise ValidationError("source is empty")
    totals = scenario_totals(records)
    for scenario, quotas in QUOTAS.items():
        for split, quota in zip(SPLITS, quotas):
            have = totals.get((split, scenario), 0)
            if have != quota:
                raise ValidationError(
                    f"{split}/{scenario} has {have} records, expected {quota}"
                )
    ids = set()
    identities = set()
    expected_counts: dict[tuple[str, str, str], int] = Counter()
    for record in records:
        record_id = record.get("id")
        if not isinstance(record_id, str) or not record_id or record_id in ids:
            raise ValidationError(f"invalid or duplicate id {record_id!r}")
        ids.add(record_id)
        if record.get("scenario") not in QUOTAS:
            raise ValidationError(f"{record_id}: unknown scenario {record.get('scenario')!r}")
        if record.get("domain") not in DOMAINS:
            raise ValidationError(f"{record_id}: unknown domain {record.get('domain')!r}")
        identity = record_identity(record)
        if identity in identities:
            raise ValidationError(f"{record_id}: duplicate authored session identity")
        identities.add(identity)
        if record["kind"] == "composition":
            if "phrase-promotion" in record["mechanisms"]:
                if (
                    record["scenario"] != "personalization"
                    or record.get("context_source") != "none"
                    or record.get("before")
                    or record.get("context")
                    or len(record["expected"]) > MAX_AUTO_LEARN_CHARS
                    or not has_mature_promotion_event(
                        record["code"], record["expected"], record.get("learning_events", [])
                    )
                ):
                    raise ValidationError(f"{record_id}: invalid phrase-promotion setup")
            if "bigram-contrast" in record["mechanisms"] and "bigram-context" not in record["mechanisms"]:
                raise ValidationError(f"{record_id}: bigram-contrast requires bigram-context")
            if "bigram-context" in record["mechanisms"]:
                if (
                    record["scenario"] != "personalization"
                    or record.get("context_source") != "session"
                    or not record.get("before")
                    or not any(
                        event.get("previous_word") for event in record.get("learning_events", [])
                    )
                ):
                    raise ValidationError(f"{record_id}: bigram-context requires session before steps and previous_word")
            if record["scenario"] != "extension":
                syllables, derived = full_pinyin(record["expected"], f"{record_id} expected")
                if record["scenario"] == "variant-correction":
                    if "control" in record["mechanisms"]:
                        if record["code"] != derived:
                            raise ValidationError(
                                f"{record_id}: code {record['code']!r} != {derived!r}"
                            )
                    else:
                        variant_kind = next(m for m in record["mechanisms"] if m in VARIANT_KINDS)
                        expected_code = variant_code(variant_kind, syllables)
                        if record["code"] != expected_code:
                            raise ValidationError(
                                f"{record_id}: variant {variant_kind} code {record['code']!r} != {expected_code!r}"
                            )
                elif record["code"] != derived:
                    raise ValidationError(
                        f"{record_id}: code {record['code']!r} != {derived!r}"
                    )
                before = record.get("before", [])
                for i, step in enumerate(before):
                    if (
                        step["type"] == "select"
                        and "expected" in step
                        and i > 0
                        and before[i - 1]["type"] == "type"
                    ):
                        chunk = step["expected"]
                        if chunk and all(is_hanzi(ch) for ch in chunk):
                            _, chunk_code = full_pinyin(chunk, f"{record_id} before[{i}]")
                            if before[i - 1]["code"] != chunk_code:
                                raise ValidationError(
                                    f"{record_id}: before[{i}] code {before[i - 1]['code']!r} != {chunk_code!r}"
                                )
            expected_counts[(record["split"], record["scenario"], record["expected"])] += 1
        for i, event in enumerate(record.get("learning_events", [])):
            _, event_code = full_pinyin(event["text"], f"{record_id} learning_events[{i}]")
            if event["code"] != event_code:
                raise ValidationError(
                    f"{record_id}: learning_events[{i}] code {event['code']!r} != {event_code!r}"
                )
            phrase_mode = event.get("phrase_mode", "frequency_only")
            if phrase_mode not in ALLOWED_PHRASE_MODES:
                raise ValidationError(
                    f"{record_id}: learning_events[{i}] invalid phrase_mode {phrase_mode!r}"
                )
            if phrase_mode == "promote_when_mature" and not has_valid_event_reading(event):
                raise ValidationError(
                    f"{record_id}: learning_events[{i}] promote_when_mature requires matching token_path reading"
                )
        if record["kind"] == "prediction":
            try:
                normalize_prediction(record)
            except ValidationError as error:
                raise ValidationError(f"{record_id}: {error}") from error
    for (split, scenario, expected), count in expected_counts.items():
        limit = expected_repeat_limit(scenario)
        if count > limit:
            raise ValidationError(
                f"{split}/{scenario} repeats target {expected!r} {count} times (limit {limit})"
            )
    collect_pairs_and_groups(records)
    missing_domains = set(DOMAINS) - {record.get("domain") for record in records}
    if missing_domains:
        raise ValidationError(f"domains without records: {sorted(missing_domains)}")


def fixture_bytes(rows: list[dict]) -> bytes:
    bits = ",\n".join("  " + json.dumps(row, ensure_ascii=False, separators=(",", ":")) for row in rows)
    return ("[\n" + bits + "\n]\n").encode("utf-8")


def cmd_build(args: argparse.Namespace) -> int:
    records = load_source()
    validate_full_source(records)
    outputs = {}
    for split, name in (("regression", "semantic-regression.json"), ("calibration", "semantic-calibration.json")):
        rows = [
            composition_fixture(record)
            for record in records
            if record.get("split") == split and record.get("kind") == "composition"
        ]
        outputs[FIXTURES / name] = fixture_bytes(rows)
    for split, name in (("regression", "prediction-regression.json"), ("calibration", "prediction-calibration.json")):
        rows = [
            prediction_fixture(record)
            for record in records
            if record.get("split") == split and record.get("kind") == "prediction"
        ]
        outputs[FIXTURES / name] = fixture_bytes(rows)
    if args.check:
        mismatched = []
        for path, payload in outputs.items():
            if not path.is_file() or path.read_bytes() != payload:
                mismatched.append(str(path))
        if mismatched:
            raise ValidationError("fixtures differ from generated output:\n  " + "\n  ".join(mismatched))
        print("fixtures match the authored source")
        return 0
    for path, payload in outputs.items():
        path.write_bytes(payload)
        print(f"wrote {path} ({len(payload)} bytes)")
    return 0


def main() -> int:
    for stream in (sys.stdin, sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    subparsers = parser.add_subparsers(dest="command", required=True)

    next_parser = subparsers.add_parser("next", help="print one or more concrete authoring briefs")
    next_parser.add_argument("--split", choices=SPLITS, default="regression")
    next_parser.add_argument("--scenario", choices=list(QUOTAS), default=None)
    next_parser.add_argument("--domain", choices=DOMAINS, default=None)
    next_parser.add_argument("--count", type=int, default=1)
    next_parser.add_argument("--seed", type=int, default=0)
    next_parser.add_argument("--out", help="write UTF-8 brief JSON to this file")
    next_parser.set_defaults(func=cmd_next)

    submit_parser = subparsers.add_parser("submit", help="validate and append authored records")
    submit_parser.add_argument("path", nargs="?", default="-", help="JSON array/object/JSONL file, or - for stdin")
    submit_parser.add_argument("--dry-run", action="store_true")
    submit_parser.set_defaults(func=cmd_submit)

    status_parser = subparsers.add_parser("status", help="show quota progress")
    status_parser.set_defaults(func=cmd_status)

    build_parser = subparsers.add_parser("build", help="compile authored source into fixtures")
    build_parser.add_argument("--check", action="store_true", help="verify fixtures match without writing")
    build_parser.set_defaults(func=cmd_build)

    args = parser.parse_args()
    try:
        return args.func(args)
    except ValidationError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
