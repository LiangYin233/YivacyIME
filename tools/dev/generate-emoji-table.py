#!/usr/bin/env python3
"""Generate the default Emoji code table from Unicode 18.0 and CLDR 49 Chinese data.

Run from any directory; downloaded sources are cached under build/emoji-sources.
From the repository root, install the build-only pronunciation dependency with:
    python -m pip install --target build/emoji-pinyin-deps pypinyin==0.55.0
Set PYTHONPATH to that directory (use an absolute path when running elsewhere), then run:
    python -B tools/dev/generate-emoji-table.py
Use --check to verify the committed table without rewriting it.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import unicodedata
import xml.etree.ElementTree as ET
from pathlib import Path
from urllib.request import urlopen

from pypinyin import Style, lazy_pinyin


ROOT = Path(__file__).resolve().parents[2]
CLDR = "https://raw.githubusercontent.com/unicode-org/cldr/release-49/common"
SOURCES = {
    "emoji-test.txt": (
        "https://www.unicode.org/Public/18.0.0/emoji/emoji-test.txt",
        "8f3735cda1f92a779d78af67cf86066bb1f07143dc22f2ac29394d9bc57ab21a",
    ),
    "zh.xml": (
        f"{CLDR}/annotations/zh.xml",
        "820de5034133077d2baa31464de0c91e748ae3c659880c2918bf6a55e560a282",
    ),
    "zh_Hant.xml": (
        f"{CLDR}/annotations/zh_Hant.xml",
        "af3512dfbb82e71d2d4dc2ca2fa42c62d689cc5457639fabca84b4f555e7cda7",
    ),
    "zh-derived.xml": (
        f"{CLDR}/annotationsDerived/zh.xml",
        "4fff4592df54051e4b8ebe49f17e3b6bd9c951303f99abeb989446b80ef64a1f",
    ),
    "zh_Hant-derived.xml": (
        f"{CLDR}/annotationsDerived/zh_Hant.xml",
        "b8864433bc633715239a8bd93834f322b10fb97561746148ebe74ce548b0d3e5",
    ),
}

# Everyday aliases take precedence over CLDR names.
COMMON_ALIASES = {
    "😊": ["开心", "開心", "高兴", "高興", "愉快", "快乐", "快樂"],
    "🙂": ["微笑", "浅笑", "淺笑"],
    "😀": ["笑脸", "笑臉", "露齿笑", "露齒笑", "笑"],
    "😄": ["咧嘴笑", "大笑", "爽朗笑"],
    "😆": ["哈哈", "笑出声", "笑出聲"],
    "😂": ["笑哭", "笑到流泪", "笑到流淚"],
    "🤣": ["笑翻", "滚地笑", "滾地笑"],
    "😅": ["尴尬笑", "尷尬笑", "苦笑"],
    "🥹": ["感动", "感動", "眼眶湿润", "眼眶濕潤"],
    "😢": ["哭", "伤心", "傷心", "难过", "難過", "悲伤", "悲傷"],
    "😭": ["大哭", "痛哭", "哭惨", "哭慘"],
    "🙁": ["委屈", "不高兴", "不高興"],
    "😔": ["失落", "沮丧", "沮喪"],
    "😞": ["失望", "泄气", "洩氣"],
    "😡": ["生气", "生氣", "愤怒", "憤怒"],
    "😠": ["恼火", "惱火", "发火", "發火"],
    "🤯": ["震惊", "震驚", "脑袋炸了", "腦袋炸了"],
    "😱": ["吓到", "嚇到", "吓一跳", "嚇一跳"],
    "😨": ["害怕", "恐惧", "恐懼"],
    "😰": ["紧张", "緊張", "冒冷汗"],
    "😳": ["脸红", "臉紅", "害羞"],
    "🥰": ["甜蜜", "被爱", "被愛", "满眼爱心", "滿眼愛心", "喜欢", "喜歡", "恋爱", "戀愛"],
    "😍": ["爱慕", "愛慕", "眼冒爱心", "眼冒愛心"],
    "😘": ["亲亲", "親親", "飞吻", "飛吻", "想你"],
    "😎": ["酷", "墨镜", "墨鏡", "酷炫"],
    "🤔": ["思考", "想一想", "考虑一下", "考慮一下"],
    "😐": ["面无表情", "面無表情", "冷淡"],
    "🙄": ["翻白眼", "无语", "無語"],
    "😏": ["坏笑", "壞笑", "得意笑"],
    "😌": ["放松", "放鬆", "安心"],
    "😴": ["睡觉", "睡覺", "晚安", "困", "困了", "睡眠"],
    "🥱": ["打哈欠", "哈欠", "困倦"],
    "🤗": ["抱抱", "拥抱", "擁抱"],
    "🫠": ["融化了", "社死", "尴尬到融化", "尷尬到融化"],
    "🫣": ["偷看", "不敢看", "捂眼偷看"],
    "🤫": ["嘘", "噤声", "噤聲"],
    "🤢": ["恶心", "噁心", "想吐"],
    "🤮": ["呕吐", "嘔吐", "吐了"],
    "🤧": ["打喷嚏", "打噴嚏", "流鼻涕"],
    "🤒": ["发烧", "發燒", "生病"],
    "🤕": ["受伤", "受傷", "包扎", "包紮"],
    "🥵": ["热死了", "熱死了", "太热", "太熱", "热", "熱"],
    "🥶": ["冷死了", "太冷", "冻僵", "凍僵", "冷"],
    "🥳": ["开派对", "開派對", "开趴", "開趴"],
    "🥺": ["可怜兮兮", "可憐兮兮", "求求"],
    "🫡": ["敬礼", "敬禮", "收到", "遵命"],
    "😮": ["惊讶", "驚訝", "哇"],
    "😲": ["吃惊", "吃驚", "目瞪口呆"],
    "😬": ["尴尬", "尷尬", "咬牙"],
    "😵": ["头晕", "頭暈", "晕头转向", "暈頭轉向"],
    "👋": ["挥手", "揮手", "你好", "您好", "再见", "再見", "拜拜", "告别", "告別"],
    "✋": ["举手", "舉手", "停一下"],
    "🖐️": ["张开手掌", "張開手掌", "五指张开", "五指張開"],
    "🫶": ["比心", "双手比心", "雙手比心"],
    "👍": ["点赞", "點讚", "按讚"],
    "👎": ["点踩", "點踩", "倒赞", "倒讚"],
    "👏": ["鼓掌", "拍手"],
    "🙌": ["欢呼", "歡呼", "举手庆祝", "舉手慶祝"],
    "🙏": ["谢谢", "謝謝", "拜托", "拜託"],
    "🤝": ["握手", "合作", "成交"],
    "✌️": ["胜利", "勝利", "耶"],
    "🤞": ["好运", "好運", "祝好运", "祝好運"],
    "👌": ["OK", "没问题", "沒問題", "可以"],
    "🤏": ["一点点", "一點點", "少许", "少許"],
    "🤙": ["打给我", "打給我", "电话联系", "電話聯繫"],
    "🫰": ["手指爱心", "手指愛心", "指尖比心"],
    "🫵": ["指着你", "指著你", "就是你"],
    "💪": ["加油", "肌肉", "强壮", "強壯"],
    "🦾": ["机械臂", "機械臂", "仿生手臂"],
    "🧠": ["大脑", "大腦", "脑子", "腦子"],
    "👻": ["鬼", "幽灵", "幽靈"],
    "💀": ["骷髅", "骷髏", "骷髅头", "骷髏頭"],
    "👽": ["外星人", "外星"],
    "🤖": ["机器人", "機器人"],
    "💩": ["便便", "大便", "粑粑"],
    "🦷": ["牙齿", "牙齒", "牙痛"],
    "🩹": ["创可贴", "創可貼", "止血贴", "止血貼"],
    "❤️": ["爱心", "愛心", "红心", "紅心", "爱", "愛", "爱情", "愛情", "我爱你", "我愛你"],
    "🧡": ["橙色爱心", "橙色愛心", "橙心"],
    "💛": ["黄色爱心", "黃色愛心", "黄心", "黃心"],
    "💚": ["绿色爱心", "綠色愛心", "绿心", "綠心"],
    "💙": ["蓝色爱心", "藍色愛心", "蓝心", "藍心"],
    "💜": ["紫色爱心", "紫色愛心", "紫心"],
    "🖤": ["黑色爱心", "黑色愛心", "黑心"],
    "🤍": ["白色爱心", "白色愛心", "白心"],
    "💔": ["心碎", "失恋", "失戀", "分手"],
    "💖": ["闪亮爱心", "閃亮愛心", "闪耀的心", "閃耀的心"],
    "💕": ["两颗心", "兩顆心", "双心", "雙心"],
    "💏": ["接吻", "接吻情侣", "接吻情侶"],
    "💘": ["丘比特之箭", "爱神之箭", "愛神之箭"],
    "💝": ["爱心礼物", "愛心禮物", "礼物心", "禮物心"],
    "💯": ["满分", "滿分", "一百分", "百分百"],
    "🔥": ["火焰", "燃烧", "燃燒", "爆火"],
    "✨": ["闪光", "閃光", "闪亮", "閃亮"],
    "⭐": ["星星", "五星", "星标", "星標"],
    "🌟": ["闪耀", "閃耀", "星光"],
    "💥": ["爆炸", "炸裂", "砰"],
    "💨": ["一溜烟", "一溜煙", "飞奔", "飛奔"],
    "💦": ["流汗", "汗水", "水花"],
    "💧": ["水滴", "露水"],
    "💢": ["怒气符号", "怒氣符號", "漫画怒气", "漫畫怒氣"],
    "💫": ["眩晕星星", "眩暈星星", "头冒金星", "頭冒金星"],
    "🫧": ["泡泡", "气泡", "氣泡"],
    "💌": ["情书", "情書", "爱心邮件", "愛心郵件"],
    "🎉": ["庆祝", "慶祝", "礼花", "禮花"],
    "🎊": ["彩带", "彩帶", "彩纸", "彩紙"],
    "🎈": ["气球", "氣球", "生日气球", "生日氣球"],
    "🎂": ["生日蛋糕", "蛋糕", "生日", "生日快乐", "生日快樂"],
    "🎁": ["礼物", "禮物", "礼品", "禮品"],
    "🎄": ["圣诞树", "聖誕樹", "圣诞", "聖誕"],
    "🎅": ["圣诞老人", "聖誕老人"],
    "🎃": ["南瓜", "万圣节", "萬聖節"],
    "🎆": ["烟花", "煙花", "烟火", "煙火", "新年", "跨年"],
    "🧧": ["红包", "紅包", "压岁钱", "壓歲錢", "春节", "春節", "过年", "過年", "新春"],
    "💐": ["花束", "鲜花", "鮮花"],
    "🕯️": ["蜡烛", "蠟燭", "烛光", "燭光"],
    "🐶": ["狗", "小狗", "狗狗"],
    "🐱": ["猫", "貓", "猫咪", "貓咪"],
    "🐰": ["兔子", "兔", "兔兔"],
    "🦊": ["狐狸", "狐"],
    "🐻": ["熊", "小熊"],
    "🐼": ["熊猫", "熊貓"],
    "🐯": ["老虎", "虎"],
    "🐷": ["猪", "豬", "小猪", "小豬"],
    "🐸": ["青蛙", "蛙"],
    "🐵": ["猴子", "猴", "猴脸", "猴臉"],
    "🐔": ["鸡", "雞"],
    "🐧": ["企鹅", "企鵝"],
    "🦆": ["鸭子", "鴨子", "鸭", "鴨"],
    "🦉": ["猫头鹰", "貓頭鷹"],
    "🦄": ["独角兽", "獨角獸"],
    "🦋": ["蝴蝶"],
    "🐢": ["乌龟", "烏龜", "龟", "龜"],
    "🐙": ["章鱼", "章魚"],
    "🐬": ["海豚"],
    "🐳": ["鲸鱼", "鯨魚", "鲸", "鯨"],
    "🍎": ["苹果", "蘋果"],
    "🍊": ["橘子", "橙子"],
    "🍋": ["柠檬", "檸檬"],
    "🍌": ["香蕉"],
    "🍉": ["西瓜"],
    "🍇": ["葡萄"],
    "🍓": ["草莓"],
    "🍒": ["樱桃", "櫻桃"],
    "🍑": ["桃子", "水蜜桃"],
    "🥭": ["芒果"],
    "🍍": ["菠萝", "菠蘿", "鳳梨"],
    "🥑": ["牛油果", "酪梨"],
    "🥕": ["胡萝卜", "胡蘿蔔", "紅蘿蔔"],
    "🌽": ["玉米"],
    "🥦": ["西兰花", "西蘭花", "綠花椰菜"],
    "🍞": ["面包", "麵包"],
    "🧀": ["奶酪", "芝士", "起司"],
    "🥚": ["鸡蛋", "雞蛋"],
    "🍳": ["煎蛋", "早餐"],
    "🥞": ["煎饼", "鬆餅"],
    "🍔": ["汉堡", "漢堡", "汉堡包", "漢堡包"],
    "🍟": ["薯条", "薯條"],
    "🍕": ["披萨", "披薩", "比萨"],
    "🍜": ["拉面", "拉麵", "面条", "麵條"],
    "🥟": ["饺子", "餃子", "水饺", "水餃"],
    "🍚": ["米饭", "米飯", "白饭", "白飯"],
    "🍣": ["寿司", "壽司"],
    "🍦": ["甜筒", "软冰淇淋", "軟冰淇淋", "霜淇淋"],
    "🍰": ["甜点", "甜點", "奶油蛋糕"],
    "🍪": ["饼干", "餅乾", "曲奇"],
    "🍫": ["巧克力"],
    "☕": ["咖啡"],
    "🍵": ["茶", "绿茶", "綠茶"],
    "🧋": ["奶茶", "珍珠奶茶"],
    "🍺": ["啤酒"],
    "🍷": ["红酒", "紅酒", "葡萄酒"],
    "☀️": ["太阳", "太陽", "晴天"],
    "🌤️": ["晴间多云", "晴間多雲"],
    "🌧️": ["下雨", "雨天"],
    "⛈️": ["雷雨", "打雷"],
    "❄️": ["雪花", "雪"],
    "🌈": ["彩虹"],
    "🌊": ["海浪", "大海", "海边", "海邊"],
    "🌪️": ["龙卷风", "龍捲風", "旋风", "旋風"],
    "🌫️": ["雾", "霧", "雾天", "霧天"],
    "🌙": ["月亮", "月色"],
    "🌸": ["樱花", "櫻花"],
    "🌹": ["玫瑰"],
    "🌻": ["向日葵"],
    "🌷": ["郁金香"],
    "🍀": ["四叶草", "四葉草", "幸运草", "幸運草"],
    "📱": ["手机", "手機"],
    "💻": ["电脑", "電腦", "笔记本电脑", "筆記型電腦"],
    "⌨️": ["键盘", "鍵盤"],
    "🖱️": ["鼠标", "滑鼠"],
    "🔋": ["电池", "電池"],
    "💡": ["灯泡", "燈泡", "灵感", "靈感"],
    "🔑": ["钥匙", "鑰匙"],
    "📚": ["书本", "書本", "书籍", "書籍"],
    "📅": ["日历", "日曆"],
    "⏰": ["闹钟", "鬧鐘"],
    "🎧": ["耳机", "耳機"],
    "📷": ["相机", "相機", "拍照"],
    "🎮": ["游戏", "遊戲", "游戏手柄", "遊戲手柄"],
    "💳": ["信用卡", "银行卡", "銀行卡"],
    "🛒": ["购物车", "購物車"],
    "☂️": ["雨伞", "雨傘"],
    "🧸": ["泰迪熊", "玩具熊"],
    "🛏️": ["床", "床铺", "床舖"],
    "🚗": ["汽车", "汽車", "开车", "開車"],
    "🚕": ["出租车", "計程車", "的士"],
    "🚌": ["公交车", "公車", "巴士"],
    "🚲": ["自行车", "自行車", "单车", "單車"],
    "🚇": ["地铁", "地鐵", "捷運"],
    "🚆": ["火车", "火車"],
    "🚄": ["高铁", "高鐵", "动车", "動車"],
    "✈️": ["飞机", "飛機", "航班"],
    "🚀": ["火箭", "发射", "發射"],
    "🚢": ["轮船", "輪船", "邮轮", "郵輪"],
    "🚁": ["直升机", "直升機"],
    "🏠": ["家", "房子", "居家"],
    "🏨": ["酒店", "飯店", "旅馆", "旅館"],
    "🏥": ["医院", "醫院", "診所"],
    "🏫": ["学校", "學校", "校园", "校園"],
    "🏖️": ["海滩", "海灘", "沙滩", "沙灘"],
    "🐤": ["小鸡", "小雞"],
    "🐒": ["猴儿", "猴兒", "猕猴", "獼猴"],
    "🐕": ["家犬", "犬"],
    "🐇": ["家兔", "白兔"],
    "🐈": ["家猫", "家貓"],
    "🤤": ["饿", "餓", "流口水"],
    "🥮": ["中秋", "中秋节", "中秋節", "月饼", "月餅"],
    "🎏": ["儿童节", "兒童節"],
    "🍻": ["干杯", "乾杯"],
    "🍽️": ["吃饭", "吃飯", "用餐"],
    "🇨🇳": ["中国", "中國"],
    "😃": ["开口笑", "開口笑", "开怀大笑", "開懷大笑"],
    "😗": ["亲吻", "親吻", "嘟嘴亲吻", "嘟嘴親吻"],
    "😑": ["无语脸", "無語臉", "闭眼无语", "閉眼無語"],
    "😒": ["不满", "不滿", "不悦", "不悅"],
    "🐅": ["猛虎"],
    "🐖": ["家猪", "家豬", "肥猪", "肥豬"],
    "🍨": ["冰淇淋", "冰激凌"],
    "🌨️": ["下雪", "雪天", "降雪", "飘雪", "飄雪"],
    "🎇": ["仙女棒", "烟花棒", "煙花棒", "焰火棒"],
    "🌅": ["早安", "早上好"],
    "🧑‍🏫": ["老师", "老師", "教师", "教師"],
    "🧑‍⚕️": ["医生", "醫生", "医师", "醫師"],
    "🧑‍💻": ["程序员", "程序員", "程式設計師", "码农", "碼農"],
    "🧑": ["黄种人", "黃種人"],
    "🧑🏻": ["白人", "白种人", "白種人"],
    "🧑🏿": ["黑人", "黑种人", "黑種人"],
    "🇭🇰": ["香港"],
    "🇲🇴": ["澳门", "澳門"],
}

PERSON_SKIN_TONES = {"🧑🏻", "🧑🏿"}
DIRECT_WORDS = {
    "#️⃣": ["井号", "井號"],
    "*️⃣": ["星号", "星號"],
    "🔟": ["十"],
    **{digit + "\ufe0f\u20e3": [word] for digit, word in zip("0123456789", "零一二三四五六七八九")},
    "📈": ["涨", "漲"],
    "📉": ["跌"],
}
SKIN_TONE_MODIFIERS = {chr(codepoint) for codepoint in range(0x1F3FB, 0x1F400)}
GENDERED_PERSONS = {"👨", "👩"}
PERSON_GROUP_MEMBERS = {"👨", "👩", "🧑", "👦", "👧", "🧒", "👶", "🧓", "👴", "👵"}
PERSON_HAIR_COMPONENTS = {"🦲", "🦱", "🦰", "🦳"}
PERSON_DIRECTION_BASES = {"🚶", "🧎", "🏃", "🧑", "👨", "👩"}
GENDERED_PAIR_EMOJIS = {"👫", "👬", "👭"}
NEUTRAL_HAND_HOLDING = "🧑‍🤝‍🧑"
JAPANESE_BUTTONS = {
    "🈁", "🈂", "🈷", "🈶", "🈯", "🉐", "🈹", "🈚", "🈲", "🈸", "🈴", "🈳",
    "㊗", "㊙", "🈺", "🈵", "🉑",
}
PINYIN_OVERRIDES = {
    "ココ": "koko",
    "サ": "sa",
    "営": "ying",
    "満": "man",
    "18禁": "shibajin",
    "漲": "zhang",
    "涨": "zhang",
    "銀行": "yinhang",
    "銀行卡": "yinhangka",
    "長笛": "changdi",
    "長號": "changhao",
    "長鼓": "changgu",
    "長頸鹿": "changjinglu",
    "长翅膀的钱": "changchibangdeqian",
    "法式长棍面包": "fashichanggunmianbao",
    "鼻子變長了": "bizibianchangle",
    "樂符": "yuefu",
    "樂譜": "yuepu",
    "調整桿": "tiaozhenggan",
    "調色板": "tiaoseban",
    "重複播放": "chongfubofang",
    "重複目前單曲": "chongfumuqiandanqu",
    "睡著": "shuizhao",
    "睡著了": "shuizhaole",
    "指著你": "zhizheni",
    "站著的人": "zhanzhederen",
    "跪著的人": "guizhederen",
    "飛機著陸": "feijizhuolu",
    "男人跳著舞": "nanrentiaozhewu",
    "披著頭紗的人": "pizhetoushaderen",
}


def read_source(directory: Path, filename: str) -> str:
    url, expected_hash = SOURCES[filename]
    path = directory / filename
    if path.exists():
        data = path.read_bytes()
    else:
        with urlopen(url, timeout=60) as response:
            data = response.read()
        directory.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    if hashlib.sha256(data).hexdigest() != expected_hash:
        raise ValueError(f"source hash does not match: {path}")
    return data.decode("utf-8")


def normalize_word(text: str) -> str:
    # Keycap symbols have spoken names; punctuation in CLDR descriptions is
    # formatting rather than part of a Chinese dictionary word.
    text = text.replace("#", "井号").replace("*", "星号")
    return "".join(character for character in text if character.isalnum())


def name_words(label: str) -> list[str]:
    place = flag_place(label)
    if place is not None:
        return [place]
    return [normalize_word(label)]


def flag_place(label: str) -> str | None:
    prefix, separator, place = label.replace("：", ":").partition(":")
    if separator and prefix.strip() in {"旗", "旗子"}:
        return normalize_word(place)
    return None


def japanese_button_glyph(emoji: str) -> str | None:
    sequence = emoji.replace("\ufe0f", "")
    if sequence not in JAPANESE_BUTTONS:
        return None
    return unicodedata.normalize("NFKC", sequence)


def code_for_word(word: str) -> str:
    override = PINYIN_OVERRIDES.get(word)
    if override is not None:
        return override
    if word.isascii():
        return word.lower()
    code = "".join(lazy_pinyin(word, style=Style.NORMAL, v_to_u=False)).lower()
    if not code or not code.isascii() or not code.isalnum():
        raise ValueError(f"could not make an ASCII pinyin code for {word!r}: {code!r}")
    return code


def is_excluded_person_sequence(emoji: str) -> bool:
    if emoji in GENDERED_PAIR_EMOJIS:
        return True
    if "\u200d" not in emoji:
        return False
    if any(character in emoji for character in ("\u2640", "\u2642")):
        return True
    if any(character in emoji for character in GENDERED_PERSONS):
        return True
    if (
        any(character in emoji for character in PERSON_HAIR_COMPONENTS)
        and any(character in emoji for character in PERSON_GROUP_MEMBERS)
    ):
        return True
    if "\u200d➡" in emoji and any(character in emoji for character in PERSON_DIRECTION_BASES):
        return True
    if emoji != NEUTRAL_HAND_HOLDING and sum(
        character in PERSON_GROUP_MEMBERS for character in emoji
    ) > 1:
        return True
    return False


def generate(directory: Path) -> list[dict[str, object]]:
    emojis = []
    for line in read_source(directory, "emoji-test.txt").splitlines():
        codepoints, _, status = line.partition(";")
        if status.split("#", 1)[0].strip() in {"fully-qualified", "component"}:
            emoji = "".join(chr(int(codepoint, 16)) for codepoint in codepoints.split())
            if emoji not in PERSON_SKIN_TONES and any(
                character in SKIN_TONE_MODIFIERS for character in emoji
            ):
                continue
            if is_excluded_person_sequence(emoji):
                continue
            emojis.append(emoji)

    annotations = {}
    for locale in ("zh", "zh_Hant"):
        entries = {}
        for suffix in ("", "-derived"):
            document = ET.fromstring(read_source(directory, f"{locale}{suffix}.xml"))
            for element in document.iter("annotation"):
                if element.attrib.get("type") == "tts":
                    sequence = element.attrib["cp"].replace("\ufe0f", "")
                    entries[sequence] = element.text
        annotations[locale] = entries

    words_by_emoji = {emoji: [] for emoji in emojis}

    def add_words(emoji: str, words: list[str]) -> None:
        aliases = words_by_emoji[emoji]
        for word in words:
            if word not in aliases:
                aliases.append(word)

    for emoji, words in DIRECT_WORDS.items():
        if emoji not in words_by_emoji:
            raise ValueError(f"direct alias uses a non-standard sequence: {emoji!r}")
        add_words(emoji, words)
    for emoji, words in COMMON_ALIASES.items():
        if emoji not in words_by_emoji:
            raise ValueError(f"common alias uses a non-standard sequence: {emoji!r}")
        add_words(emoji, words)

    # Simplified names precede traditional names when regional wording differs
    # (for example, 大笑 names different faces in the two locales).
    for locale, entries in annotations.items():
        for emoji in emojis:
            if emoji in PERSON_SKIN_TONES or emoji in DIRECT_WORDS:
                continue
            if japanese_button_glyph(emoji) is not None:
                continue
            label = entries[emoji.replace("\ufe0f", "")]
            add_words(emoji, name_words(label))

    for emoji in emojis:
        glyph = japanese_button_glyph(emoji)
        if glyph is None:
            continue
        add_words(emoji, [glyph])

    missing = [emoji for emoji in emojis if not words_by_emoji[emoji]]
    if missing:
        raise ValueError(f"Emoji have no aliases: {missing!r}")
    result = []
    # Preserve the original first entry and its label.
    for emoji in ["😊", *(emoji for emoji in emojis if emoji != "😊")]:
        label = annotations["zh"][emoji.replace("\ufe0f", "")]
        button_glyph = japanese_button_glyph(emoji)
        place = flag_place(label)
        codes = []
        for word in words_by_emoji[emoji]:
            code = code_for_word(word)
            if code not in codes:
                codes.append(code)
        result.append({
            "codes": codes,
            "emoji": emoji,
            "label": (
                DIRECT_WORDS[emoji][0]
                if emoji in DIRECT_WORDS
                else button_glyph
                if button_glyph is not None
                else COMMON_ALIASES[emoji][0]
                if emoji in PERSON_SKIN_TONES or emoji == "😊"
                else place
                if place is not None
                else label
            ),
        })
    return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-dir", type=Path, default=ROOT / "build/emoji-sources")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    entries = generate(args.source_dir)
    rendered = "[\n" + ",\n".join(
        "  " + json.dumps(entry, ensure_ascii=False) for entry in entries
    ) + "\n]\n"
    target = ROOT / "assets/extensions/emoji.json"
    if args.check:
        if target.read_bytes() != rendered.encode("utf-8"):
            raise SystemExit("default Emoji table differs; rerun this script without --check")
    else:
        target.write_text(rendered, encoding="utf-8", newline="\n")
    print(f"{len(entries)} Emoji, {sum(len(entry['codes']) for entry in entries)} codes")


if __name__ == "__main__":
    main()
