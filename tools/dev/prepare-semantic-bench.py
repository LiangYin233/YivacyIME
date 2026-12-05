#!/usr/bin/env python3
"""Regenerate the project-authored Semantic Bench fixtures."""

import argparse
import json
from pathlib import Path

from pypinyin import lazy_pinyin

out = Path(__file__).resolve().parents[2] / 'tests' / 'fixtures'
fixed = []
calibration = []


def pinyin(text):
    return lazy_pinyin(text, v_to_u=False)

def add(rows, expected, tag, domain='daily', group=None, code=None, **extra):
    syllables = pinyin(expected)
    assert len(syllables) == len(expected) and all(s.isascii() and s.isalpha() for s in syllables), (expected,syllables)
    code = code or ''.join(syllables)
    assert 0 < len(code) <= 64, (expected, code)
    prefix = 'reg' if rows is fixed else 'cal' if rows is calibration else 'topical'
    key = f'{prefix}-{len(rows)+1:03}'
    source = extra.pop('source', 'authored-for-yivacyime')
    rows.append(dict(id=key, tag=tag, code=code, expected=expected, syllables=syllables,
                     domain=domain, group=group or key, source=source, **extra))

def natural(rows, domain, text):
    for line in text.split():
        add(rows, line, 'conversion', domain)

natural(fixed, 'daily', '''
雨伞 车票 外卖 备用钥匙 小区门口 洗衣凝珠 周末值班 咖啡少糖
你先把外套穿上 我从地铁口出来了 冰箱里还有半盒牛奶
下楼时顺便带走垃圾 那家面馆今天不开门 明早记得给花浇水
我把新买的锅放在灶台上 你到楼下了就给我打电话
晚上回家的时候记得把门锁好 把冰箱上面的那袋面包带过去
那条小路下过雨以后不太好走
''')
natural(fixed, 'work', '''
抄送 请假 报销 附件失效 工期调整 会议纪要 版本冻结
审批已经通过 稍后补齐发票 这批物料周五到
今天的例会改到下午 你把修改意见汇总一下
新同事的门禁还没开通 请把截图发到讨论群里
我们先核对这周的排班表 把更新后的报价表发给客户
请按最新统计结果填写这张表 项目结束后记得归还借用设备
明天下午之前把文件交给财务
''')
natural(fixed, 'information', '''
低压 回潮 候鸟 水温变化 耐阴植物 果实成熟
高原反应有哪些症状 这个菜能用烤箱加热吗
如何判断西瓜是否成熟 夏至过后白天会变短吗
这条河的源头在什么地方 附近哪里可以修折叠自行车
干燥的空气为什么容易产生静电
日常饮水量跟运动强度有什么关系
多晒太阳是否会加快纸张变黄
''')
natural(fixed, 'technical', '''
端口 编码 依赖 回归测试 线程安全 状态同步 二次提交
缓存什么时候会失效 日志里只有超时提示
把输入事件放进队列 这个字段允许传空值
先检查文件是不是只读 发布前要更新依赖锁文件
网络抖动会影响重试间隔 请先记录出现错误时的请求参数
读写操作都在同一个线程里执行 先在本地复现再上传最小示例
''')
assert len(fixed) == 70, len(fixed)

def typed(text):
    return dict(type='type', code=''.join(pinyin(text)))

def selected(text):
    return [typed(text), dict(type='select', text=text, expected=text)]

def contrasts(rows, text):
    for line in text.strip().splitlines():
        left, first, right, second = line.split('|')
        assert pinyin(first) == pinyin(second), (first, second, pinyin(first), pinyin(second))
        group = f'{"reg" if rows is fixed else "cal"}-pair-{len(rows)+1:03}'
        for context, target in [(left, first), (right, second)]:
            if len(target) == 1:
                tag = 'context-character'
            elif len(target) <= 4:
                tag = 'context-word'
            else:
                tag = 'context-sentence'
            before = [step for chunk in context.split('/') for step in selected(chunk)]
            add(rows, target, tag, 'controlled', group, before=before, pair=group)

contrasts(fixed, '''
米/已经/熬成/了|粥|每个/项目/持续/一|周
这本书/还剩/最后/一|章|墙上/还差/一|张
草稿/改完/以后/请你|再|我/现在/就|在
办公用品/一共/两|件|二楼/办公室/有/两|间
他/做事情/很/认|真|这个/鞋底/没有/一根|针
每隔/几秒/就/看一下|表|字画/先/送到/店里/装|裱
我想/给/面条/加点|醋|诊断/结果/要/尽快/催|促
运动服/洗好/已经/晾|干|包里/放了/一根/鱼|竿
方案/还没|实施|证据/能/还原|事实
我们/要/重新/评估|工时|可以/用/这个|公式
看/卷面/上的|分数|数/一下/给/每个人/发的|份数
她/戴上/了/新买/的|首饰|领队/用/简单/的|手势
大家/都在/担心/手术/的|风险|这一带/属于/上海/的|奉贤
下周/车间/准备|复工|球队/缺/一个|副攻
上下车/的/时候/请/看好|行李|祭拜/之前/主持人/先|行礼
路边/有/一家/卖/炒饭/的|餐馆|学校/组织/我们/去/博物馆|参观
这个/小朋友/正在/耐心/地|识字|动物园/里/新来/了/两只|狮子
物流/单号/跟/订单/显示/的|一致|这种/药/对/炎症/有/一定/的|抑制
这台/车/需要/更换|轮胎|明天/要/去/新疆/的|轮台
白纸/上面/写着/两行|诗句|这个/通知/刚刚/发到/了|市局
学校/下周/要/考|期中|订/的/三本书/已经/送来/了|其中
教室/里/的/男生/听见/有人/敲门|他跑去开门|楼下/的/女/同学/听见/有人/敲门|她跑去开门
妈妈/没有/带/钥匙|她在外面等着|爸爸/忘了/门禁/卡|他在外面等着
走廊/里/的/狗/听到/了/脚步声|它跟着跑过来了|大哥/看见/了/邻居|他跟着跑过来了
阿姨/问/妈妈/什么/时候/回来|她说明天去接你|叔叔/问/爸爸/什么/时候/回来|他说明天去接你
''')
assert len(fixed) == 120, len(fixed)

def variants(rows, kind, texts):
    for text in texts.split():
        reading = pinyin(text)
        clean = ''.join(reading)
        if kind == 'initials':
            alt = ''.join(s[0] for s in reading)
        elif kind == 'mixed':
            alt = reading[0] + ''.join(s[0] for s in reading[1:])
        elif kind == 'omission':
            alt = clean[1:]
        elif kind == 'transpose':
            index = next(i for i, (a, b) in enumerate(zip(clean, clean[1:])) if a != b)
            alt = clean[:index] + clean[index+1] + clean[index] + clean[index+2:]
        elif kind == 'neighbor':
            adjacent = dict(a='s', b='n', c='v', d='f', e='r', f='g', g='f', h='j',
                            i='o', j='k', k='l', l='k', m='n', n='m', o='p', p='o',
                            q='w', r='f', s='a', t='y', u='i', v='f', w='e', x='c',
                            y='u', z='x')
            index = next((i for i, ch in enumerate(clean) if ch in 'gdrv'), 0)
            alt = clean[:index] + adjacent[clean[index]] + clean[index+1:]
        assert alt != clean
        group = f'{"reg" if rows is fixed else "cal"}-variant-{len(rows)+1:03}'
        add(rows, text, 'variant-control', 'controlled', group)
        add(rows, text, 'variant-'+kind, 'controlled', group, code=alt, input_origin='synthetic')

variants(fixed, 'initials', '使用说明 操作系统 施工现场 身份证明 节能减排')
variants(fixed, 'mixed', '公交车站 按时到达 园区入口 常用联系人 机械制造')
variants(fixed, 'omission', '汇款信息 进度通知 密码重置')
variants(fixed, 'transpose', '交易记录 循环播放 行李托运 修改密码')
variants(fixed, 'neighbor', '光线充足 经营范围 省道封闭')

def sessions(rows, kind, text):
    for line in text.strip().splitlines():
        prefix, target = line.split('|')
        if kind == 'partial':
            first, second = prefix.split('+')
            steps = [typed(first + second), dict(type='select', text=first),
                     dict(type='commit', expected=first+second)]
        elif kind == 'edit':
            steps = [dict(type='type', code=typed(prefix)['code']+'x'), dict(type='backspace'),
                     dict(type='select', text=prefix, expected=prefix)]
        else:
            steps = [step for chunk in prefix.split("/") for step in selected(chunk)]
            if kind == 'punctuation':
                steps.append(dict(type='literal', text='。'))
            if kind == 'reset':
                steps.append(dict(type='reset'))
        add(rows, target, 'session-'+kind, before=steps)

sessions(fixed, 'partial', '''
北京+机场|打车过去
上海+地铁|坐到终点站
安全+出口|请勿堆放杂物
周日+上午|上门安装
电脑+键盘|坏了两个键
会议+安排|已经发出
''')
sessions(fixed, 'edit', '''
明天|几点出发
明白|我这就去办
检查|发现两个问题
文件|请先确认一下
收货|我已经签字
市场|早上九点开门
''')
sessions(fixed, 'punctuation', '''
今天不去了|下周有空再约
我刚刚到家|你也早点回去
可以发货了|地址是上次那个
外面下雨|出门带把伞
时间还早|坐下来歇一会
已经关机|明天再开电脑
''')
sessions(fixed, 'reset', '''
你好|重新开始
我先走了|输入下一条消息
明天见|会议推迟
晚上好|打开搜索
收到|需要重新登录
天气很好|出门骑车
''')
sessions(fixed, 'continuous', '''
这是备用方案|需要的时候再启用
快到饭点了|我们去楼下吃饭
门已经修好|以后随手关门
他在客厅|正在找电视遥控器
我不坐公交|今天准备步行回家
手机没有信号|到室外再试一次
''')
for text in '沙漠苔藓 灰冠鹤 力反馈手套 黑颈鸬鹚 烧蚀层 弯月形液面 微型光谱仪 旁瓣抑制 频谱泄漏 扩散焊接'.split():
    add(fixed, text, 'long-tail', 'technical')
assert len(fixed) == 200, len(fixed)

natural(calibration, 'daily', '''
充电头 公交卡 换季衣物 手磨咖啡 生日蛋糕 临时停车
买些新鲜的蔬菜回去 你看见桌上的电池了吗
窗外好像有猫在叫 阳台上的拖鞋还没有收
''')
natural(calibration, 'work', '''
培训签到 开票信息 加急处理 工位调整 周报汇总 核对时间
这份登记表少了两列 请在提交报告前检查数字
改好的宣传页放在共享目录 需要把本月底的库存重新盘点
''')
contrasts(calibration, '''
秋天/适合/做|柿饼|画里/站着/两个|士兵
新/盖楼/的/地段/挺好/离/市区/也很|近|邮箱/里/的/验证码/已经/用|尽
办公桌/下面/发现/一个/旧/的|纸箱|这张/示意图/有/两个/箭头|指向
门口/摆了/一只/铜/制/的|铃|体温计/的/指针/正好/指向|零
他说/自行车/借给/朋友/了|他要坐地铁回去|她说/电动车/在/修理|她要坐地铁回去
''')
variants(calibration, 'initials', '综合查询')
variants(calibration, 'mixed', '登录页面')
variants(calibration, 'omission', '票据清单')
sessions(calibration, 'continuous', '''
她/去/拿/资料/了|我们先把座位安排好
今天需要早点下班|回去帮忙收拾屋子
小票放在口袋里|结账后还要开发票
物流刚刚更新|预计后天才能到货
''')
assert len(calibration) == 40, len(calibration)

contrasts(fixed, '''
厨房/少了/一袋|盐|远远/就能/看到/那片/山|岩
两棵/小树/之间/拉了/一条|线|小镇/属于/邻近/的|县
鞋匠/用/锤子/敲进/一颗|钉|风吹走了/棚子的|顶
这道题/要保留/两位|数|司机/把车/停在/一棵|树
切菜/请用/这把|刀|小船/划到/一座|岛
说好/明天/早点|起|孩子/跑累了/在/喘|气
他/把椅子/往这边/搬了/一|把|门上/的/窗户/一共有|八
院子/里/长着/一棵|松|麻烦/把书/给我|送
手机/换了/一块/电|池|现在/买票/已经/太|迟
外面/的/草/长得/很|高|桌上/摆了/一块/年|糕
她/今年/正好/二十|岁|他/不小心/把/碗/打|碎
平板/上的/字体/很|细|后台/正准备/下一场/的|戏
入秋/以后/水温/很|低|窗外/的/水珠/向下|滴
旧书/按/两元/一斤|卖|排队/的人/都想/来|买
时间/请约在/明天/早|晨|他/的/姓/写作|陈
工作/结束/以后/可以/提前|离|街角/那个/孩子/名叫|黎
预计/售价/约为/三百|元|这间/会客室/的/桌子/是|圆
房间/中央/悬着/一盏|灯|如果/车还没到/就在/门口|等
先把/玻璃杯/用水/冲|净|玻璃门/后面/挂着/一面|镜
这盆/盆栽/刚刚/发|芽|奶奶/装了/一颗/假|牙
司机/把车/停在了/桥|边|我/喜欢/用/藤条/手工|编
书桌/底下/发现/一张|纸|这份函件/托他/转|致
操场/跑了/整整/三|圈|请把/购物/优惠|券
冷库/的/温度/马上/回|升|给点评/时/请用/平静/的|声
每学期/举行/一次/学生|体测|这次/新/稿/要调整|题册
这张/地图/标的是/一座|古城|就在/省城/西郊/有一座|谷城
办理/相关/手续/需要/出示|证件|历史课/讲到/明朝/的|政见
我们/已经/举行了/第一次|面谈|他/上个月/睡醒/以后/突然/出现|面瘫
班里/最近/正在/选|班长|本周/报纸/的|版长
他/计划/等/材料/到齐/再|签字|老师/说/入门/先学/一|千字
月底/要/完成/服务/项目/的|交付|站在/他/身后/的是/孩子/的|教父
老师/刚把/黑板/擦干净|他正在写板书|老师/把/板书/交给/女同学|她正在写板书
女同学/拿到/最后/一张/票|她准备去看电影|男同学/说/票买好了|他准备去看电影
我看见/小猫/跳进了/书房|它正在窗边睡觉|弟弟/说/想在/那个/地方/睡|他正在窗边睡觉
师傅/说/螺丝/装好了|他准备把箱子合上|妈妈/正在/整理/行李|她准备把箱子合上
女邻居/忘了/带/门卡|她还站在楼道里|男邻居/忘了/拿/钥匙|他还站在楼道里
男编辑/收到了/读者/来信|他打算回邮件|女同事/打开了/工作/邮箱|她打算回邮件
昨晚/我/让爸爸/帮忙/取包裹|他把快递带回来了|妈妈/说/下班/顺路/去取|她把快递带回来了
外婆/给我/拨通/了电话|她把经过说了一遍|哥哥/答应/解释/这件事|他把经过说了一遍
父亲/看看/墙上/的/钟|他准备提前出门|母亲/已经/穿上/外套|她准备提前出门
哥哥/提起/包/就/往外/跑|他忘了带雨伞|姐姐/急着/去/赶车|她忘了带雨伞
同桌/的/猫/在/追/毛线|它把杯子碰倒了|坐/旁边/的/男同学/转身/找书|他把杯子碰倒了
看见/姑姑/拿出/缝衣针|她要补一件衣服|裁缝/是个/上了年纪/的/老头|他要补一件衣服
男同事/说/对这个/数字/有疑问|他需要再核对一次|女会计/拿走了/旧/账本|她需要再核对一次
女服务员/端来/最后/一盘菜|她又去拿筷子了|男服务员/刚/把/菜/放下|他又去拿筷子了
叔叔/拿起/地图/仔细看了看|他发现走错路了|阿姨/回头/找路标|她发现走错路了
插头/旁边/有一个/电|源|窗口/贴着/招聘/店|员
这台/设备/仍然/出现|故障|表演结束/观众/热烈|鼓掌
店里/买了/一公斤|梨|他们/听到广播/立即/撤|离
看完/书/请放回/书|架|这辆车/今天/开始/降|价
远处/传来/火车/的|汽笛|老师/用故事/给学生|启迪
这个/排班表/由/项目/负责|人|我/把/事情/全都/承|认
排队/请先/到/前台/完成|登记|从这里/进闸/就可以|登机
考试/最重要/的是/保持|清醒|事故/之后/我为此/感到|庆幸
大门/前面/立着/两根|柱子|她/去/市场/买了/两串|珠子
请你/确定/材料/已经|齐全|金融/课/讲到/股票|期权
大会/最后/要安排/现场|提问|护士/每天/都会/记录/病人/的|体温
已经/把/差旅费/提交|报销|听到/这个/笑话/大家/集体|爆笑
我/在听/他的/成长|经历|他/是/这家公司/的/销售|经理
鱼缸/水面/有一层|浮沫|伤口/愈合/前/请勿|抚摸
附近/有人/将/旧家具/低价|出售|下次/有人/遇到困难/要及时|出手
提交/之前/先确认/订单|编号|辫子/已经/全部|编好
我/想/留意/快递/什么时候|发货|他/生气/的时候/往往/会|发火
她/穿过/一个/小|巷子|我/打开/一个/木|箱子
下午/两点/请去/医院|挂号|今天/要把/门牌/全部|挂好
她/忽然/开始/对我|微笑|哥哥/说/家里的/猫/有一点|微小
她/乘坐/火车/来到/城市|中心|他/在/工作中/表现得/很|忠心
秋天/农民/忙着/收|粮|做菜/请/先把/水/放|凉
旁边/有一条/清澈的/小|溪|新货/分开/存放/在仓库/以|西
房间/里/还/点着/一支|烛|山里/到处/长着/翠|竹
她/已经/到酒店/住了/两|宿|妈妈/这个月/开始/吃|素
把/照片/打印/在/薄薄的/一|页|傍晚/回来/天已经/入|夜
沙发/上/那件衣服/是/我的|袍|快迟到了/快点/往前|跑
太阳/还没/落下/天还是|亮|米饭/剩下/了/很少/的|量
妈妈/戴着/一顶/草|帽|热水壶/的/盖子/正/往外|冒
''')
contrasts(calibration, '''
她/指着/山下的/一棵|柳|一周/里的/第六天/是/周|六
刚刚/画完/这个/大字/还需要/加一|笔|现在/该/轮到/我们/来|比
屋檐/下面/有一个/鸟|窝|去山上/要先/把栏杆/紧紧|握
小狗/太小/不敢/咬/骨|头|车站/的人/挤得/不|透
大家/休息/时/先喝一杯|茶|两件/衣服/的价钱/相|差
风把/图纸/吹到了/河的/另一|岸|房间/没有/开灯/很|暗
他/拿了/一把/小|铲|这家/工厂/主要/生|产
她/专心/地/练/字/已经/多年/坚持/不|懈|刚/捕到/两只/海|蟹
他/急急忙忙/登上/回家的/飞|机|过年/家里/准备了/一只|鸡
这里/的大树/有/五十/年/树|龄|他/拆开礼盒/发现/一串/铜|铃
新鲜/的水果/直接/吃/口感|清甜|大家/期待/明天/会是/大|晴天
妹妹/去了/厨房|她正在煮面条|哥哥/说/肚子饿了|他正在煮面条
男生/走到/后院/拿起了/水管|他给花浇了水|母亲/晚饭后/去了/院子|她给花浇了水
小狗/从椅子下/钻出来|它一直摇尾巴|弟弟/正在/学/怎么/扮/小狗|他一直摇尾巴
姑姑/到了/楼下/停车场|她打开了后备箱|叔叔/说/东西/都放在/车里|他打开了后备箱
我请/女同事/先/看一眼/报表|她发现少了一行|主管/是个/男的/刚刚/看过/数据|他发现少了一行
姐姐/回家/踢掉了/鞋子|她打算先洗个澡|爸爸/刚从/球场/回来|他打算先洗个澡
小姨/明天/要去/外地/培训|她需要带上证件|哥哥/准备/上午/去/办理/业务|他需要带上证件
办公室/的/男/值班员/已经/到岗|他留了一盏灯|女/保洁员/临走/看了看/办公室|她留了一盏灯
弟弟/从厨房/探出头/来|他问我汤好了没有|姐姐/闻到了/厨房里/的香味|她问我汤好了没有
男同事/收到/新的/日程表|他准备改签车票|小刘/姐姐/要/晚一天/回家|她准备改签车票
小姑娘/在/学校门口/等家长|她把校服外套脱了|小男孩/在/操场上/跑了两圈|他把校服外套脱了
小狗/跑向/前面/的/水坑|它踩了一脚泥|小男孩/刚下了/公交车|他踩了一脚泥
爷爷/坐在/餐桌/旁|他在剥煮熟的鸡蛋|奶奶/给我/拿来了/早餐|她在剥煮熟的鸡蛋
车站/坐着/一位/男乘客|他想找个地方休息|车站/有个/女游客/走累了|她想找个地方休息
''')

# Each neutral control retains the same group and code as its contrast side.
fixed_pairs = [row for row in fixed if row.get('pair')]
for index in range(0, len(fixed_pairs), 8):
    for side in fixed_pairs[index:index + 2]:
        add(fixed, side['expected'], 'context-neutral', 'controlled',
            side['group'], code=side['code'])


variant_words = {
'initials': '''市政工程 城市规划 民用航空 客运中心 高速公路 消防通道 医疗保障 业务办理 劳动合同 办公用品 流动人口 公园管理 交通管制 质量监督 社区服务 公共设施 预约挂号 交通枢纽 紧急救援 防灾减灾 司法解释 学籍管理 生活垃圾 无线网络 电源接口 数据备份 文件系统 并行计算 指令缓存 安全协议''',
'mixed': '''设备维护 权限设置 屏幕亮度 在线客服 桌面通知 热点共享 插件管理 文件传输 自动保存 定时关机 任务切换 表单验证 地图导航 语音识别 病历复印 退款流程 物流查询 会员折扣 高温预警 行车记录 志愿活动 景点门票 公共图书馆 网络打印机 办公自动化 电池充电器 便携投影仪 早餐自助餐 食品添加剂 路面排水沟''',
'omission': '''电子凭证 短期培训 新增地址 转接线路 账户注销 错峰出行 延期交货 信号干扰 本地部署 会议通知 个人信息 缴费窗口 预订成功 货款到账 技术支持 咨询电话 值班人员 压力测试 校园开放 商品库存 自动对焦 暂停营业''',
'transpose': '''开工时间 长期稳定 负载均衡 镜头清洁 城区改造 社区医院 意见反馈 准时下班 临时请求 订单详情 连接超时 充电功率 流量控制 合同附件 客房服务 课程表格 描述信息 高铁换乘 零件更换 房屋维修 设备检修 定期保养''',
'neighbor': '''电子档案 远程桌面 现场勘查 高层建筑 独立电源 个性推荐 调查结果 广播频道 电气线路 固定车位 电脑配件 服务大厅 读卡器 公交总站 高速入口 雨水管道 放假安排 过期提醒 诊断工具 光学镜头 联动机制 发布计划'''}
variant_fixed = {'initials': 17, 'mixed': 17, 'omission': 16, 'transpose': 15, 'neighbor': 15}
for kind, texts in variant_words.items():
    words = texts.split()
    cutoff = variant_fixed[kind]
    variants(fixed, kind, ' '.join(words[:cutoff]))
    variants(calibration, kind, ' '.join(words[cutoff:]))

session_targets = {
'partial': '''
航班换到旁边的登机口 换乘需要走到站台另一边 看看楼下的指示箭头
安装师傅已经到了小区门外 今天换一只无线鼠标 请到前台拿一张纸
快检一下行李里有没有水瓶 先沿着蓝色标线往前走 问问还有没有空位
请快一些免得耽误下一站 车到时站在白线外面 等下还有一班区间车
到了以后把定位发给司机 请统一从西侧通道进场 工作人员正在核对预约码
你可以把箱子放到三号柜子 等人齐了再听领队的说明 这里早上六点半开放
临出站记得取回你的证件 请在广播开始以后再上车 下楼就能看见候车大厅
估计要在下一层换乘 可以先过去排队买票 预计比原计划晚一刻钟
下车后请从南口走过去 留出二十分钟办理手续 看看柜台有没有开门
请提醒老人带上身份证 一直往前就是候车区 能不能提前办理寄存
''',
'edit': '''
你今天什么时间有空 我们晚上约在图书馆门口 这个需要按大小排列
请把修改记录连同原文件发来 那我晚一点再联系你 页脚的日期还没更新
等我回公司以后再仔细看 请把剩下两条改成简体 修改后请在群里说一声
最后一个选项不需要勾选 图片附件可以过一会补上 这两份表格的格式要统一
显示在首页的名称有点长 写完后记得检查人名和日期 应该先把出错的那条撤回
阅读时可以用下面的示意图 我看到的数字跟你的不一样 门牌号码挪到了右上角
包裹上面的标签有点模糊 你记得给我留一个停车位 已经替你把备用材料放好了
送水的车进不来请到外面取货 你能把这一列全选再复制吗 名单右边还缺一项联系方式
我下午可以帮你一起核对 给我的那个参数和以前一样 广播内容还需要加一句提醒
照片里那一份才是今天的版本 发出之前让同事再看一眼 园区门口还在维修路面
''',
'punctuation': '''
到时候咱们围着水塘走两圈 这次找个离停车场近的入口
看天气预报说下午有阵雨 先给司机打个招呼说晚到
我出门时会把垃圾带走 你明早可以试一试那台打印机
阳台外边的水管已经换掉 送货时间照旧定在星期六
到菜场顺便打听一下价格 家里的热水要等一会才有
不要忘了确认最后一份付款 早餐前别急着把烤箱关掉
冰柜顶上的饭盒是空的 小周让我转交一份钥匙
等风小一点再把窗户打开 先找物业确认车位编号
那场展览下周一要换主题 两点钟来应当还赶得及
这家铺子每个月最后一天休息 那时候地铁通常还没收班
买不到票就改坐早班大巴 一楼的维修箱放着绝缘手套
进侧门前请先扫一下签到码 下午会有人把用具送回来
店门口种了两株大叶植物 河对面的游船正在维修
纸箱底部已经贴好胶带 跑步的时候请绕开施工区域
出门前请检查煤气阀门 取件码到晚上才会失效
''',
'reset': '''
请新建一份个人资料表 我准备换一个搜索关键词 需要预约下个月的体检
周五下午安排人员巡检 帮我查一查中转站的名字 我想弄清楚电源怎么接
一会请切换到会议频道 这个页面能不能导出表格 今天的数据还没上传
我要重新填写送货信息 请把收件人改为办公室 你能找到那封确认邮件吗
先登录再打开付款页面 下次有空去看看旧站台 教学楼中间的门锁坏了
最靠窗的那排暂时封闭 请找司机确认一下路线 那个公园早上不会收费
我想买一个新的充电底座 今天家里需要交水电费 你把这张纸收进文件袋
东边新开了一家水果摊 长焦镜头先放在这个柜里 这个月有两天轮到我值班
我想用另一个帐号试试看 帮我找人换一下楼道灯泡 目前还有几个房间待清理
我打算把旧版号再检查一遍 他在门外等我拿通行证 补办手续可以留到周日
''',
'continuous': '''
晚一点可以去操场散步 阳台上那双袜子刚刚洗完
我们可以先把侧门锁起来 记得添点水然后把火关小
先在入口旁集合再分头去找 麻烦把那摞纸从桌上拿走
我想先把药放进随身的小包 走之前把这层楼的灯也关了
等池塘解冻以后再来看水鸟 麻烦把预订号念给我听一下
冷藏柜那边可以找到新牛奶 停车场出口往前还有一段路
请提醒前台那个座位留给我 先检查包裹里面有没有裂纹
下午要统计所有柜台的缺货 这几张照片你随时可以删除
我再问一下维修员怎么操作 你帮忙把旧瓶子收进纸箱里
她的表格下午会统一整理 过斑马线以前先看一看左边
最后把剩下的饭分成两份 原本约好一起回家吃饭
你可以把换下来的玻璃带走 请告诉我需要安装哪些软件
麻烦到楼下给我拿一张发票 你也可以坐到靠过道的座位
里面的排气扇应该还开着 帮我再仔细看看上面的图案
小卖部还有一些低糖饮料 图书馆的门钥匙还在我这里
明天把纸袋交给学校的门卫
'''}
session_prefixes = {
'partial': '广州+南站 成都+东站 南京+机场 杭州+西湖 深圳+机场 武汉+地铁',
'edit': '刚才 记得 稍后 没事 已经 明早',
'punctuation': '我们走吧 开门了 可以了 客人到了 先这样 辛苦了',
'reset': '可以 知道 好的 等等 再见 明白了',
'continuous': '我/先/去/拿/东西 刚才/打过/电话 我们/到了 天气/不错 大家/已经/到齐 你/先/吃饭',
}
for kind, text in session_targets.items():
    prefixes = session_prefixes[kind].split()
    for index, target in enumerate(text.split()):
        rows = fixed if index < 24 else calibration
        prefix = prefixes[index % len(prefixes)]
        sessions(rows, kind, f'{prefix}|{target}')

long_tail = '''
偶极天线 谐波抑制 高压配电 电弧检测 磁环电感 片式电容 熔断电阻 热敏电桥
线性稳压器 二极管阵列 精密衰减器 多路复用器 幅频响应 群延迟 鹅颈话筒
卷积积分 均方根误差 散斑干涉 偏振滤镜 焦平面阵列 离轴反射 全息光栅
沼泽浮岛 沙洲植被 候鸟迁飞 盐碱滩涂 冰缘地貌 河床袭夺 河口潮差
灰背隼 苍耳叶甲 草地鹨 短嘴金丝燕 小斑啄木鸟 白腹鸫 赤颈鸭 山椒鸟
普通翠鸟 棕背伯劳 白腰草鹬 桑蚕蛹 岩生报春 松萝地衣 羊肚菌菌丝
金属间化合物 切向载荷 应力松弛 晶界滑移 射流空化 磁性流体
静压导轨 疲劳极限 介电损耗 多孔陶瓷 渗流速度 声发射探头
'''.split()
for index, text in enumerate(long_tail):
    add(fixed if index < 40 else calibration, text, 'long-tail', 'technical')

for index, line in enumerate(Path(__file__).with_name('semantic-tatoeba.tsv').read_text(encoding='utf-8').splitlines()):
    sentence_id, contributor, sentence = line.split('\t')
    add(fixed if index < 260 else calibration, sentence.rstrip('。！？'), 'conversion', 'tatoeba',
        source={'collection': 'Tatoeba', 'url': f'https://tatoeba.org/en/sentences/show/{sentence_id}',
                'contributor': contributor, 'license': 'CC-BY-2.0-FR'})

natural(fixed, 'technical', '''
先检查目标磁盘的剩余容量 日志按写入顺序保存在本地 解码结果来自刚刚加载的词典
切换网络后应用会重新连接 抓取的样本全部保存在云盘 权限配置写在部署工具里
这个接口只能接收文本数据 先在样例里加入一组边界输入 每次启动都会重新读取缓存
下载完之后验证文件的摘要 页面滚动时先暂停背景动画 两个按钮可以共用同一条指令
浏览器会在登录后保存会话 按照时间顺序整理提交记录 前端显示的版本号来自配置
请把告警规则写进测试计划 打开窗口后记得切换输入状态 程序在后台检查更新包的签名
通过预览先核对候选显示顺序 输入过长时可以拆成几段提交
''')
assert len(fixed) == 1000, len(fixed)
assert len(calibration) == 250, len(calibration)
topical = []
topics = {
    'artemis': ('https://www.nasa.gov/mission/artemis-ii/', '阿耳忒弥斯二号 猎户座飞船 载人绕月任务 绕月飞行 飞船再入大气层 搜索绕月任务的乘组名单'),
    'world-cup': ('https://www.fifa.com/en/tournaments/mens/worldcup/canadamexicousa2026', '美加墨世界杯 世界杯赛程 四十八支球队 世界杯淘汰赛 查看小组赛的比赛结果 查一下举办比赛的城市'),
    'winter-paralympics': ('https://www.paralympic.org/milano-cortina-2026', '米兰科尔蒂纳冬残奥会 冬残奥冰球 残奥越野滑雪 轮椅冰壶赛程 查找残奥冬季两项的比赛记录 打开冬残奥会的项目列表'),
    'indoor-athletics': ('https://www.worldathletics.org/competitions/world-athletics-indoor-championships/kujawypomorze26', '世界室内田径锦标赛 波兰库亚维波美拉尼亚 室内撑杆跳高 六十米栏 查看室内田径比赛成绩 打开室内田径的比赛日程'),
}
for topic, (url, prompts) in topics.items():
    for text in prompts.split():
        add(topical, text, 'topical', topic, source={
            'url': url, 'as_of': '2026-12-05', 'text_origin': 'authored-prompt',
        })

def validate_split(rows):
    identities = {(row['code'], row['expected'], json.dumps(row.get('before'))) for row in rows}
    if len(identities) != len(rows):
        raise ValueError('duplicate input/target/replay in one split')
    if len({row['id'] for row in rows}) != len(rows):
        raise ValueError('duplicate case ID in one split')


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--check', action='store_true', help='verify checked-in fixtures')
args = parser.parse_args()

seen = {field: set() for field in ('id', 'expected', 'group', 'pair_code')}
for name, rows in [('semantic-regression', fixed), ('semantic-calibration', calibration),
                   ('semantic-topical-2026-12-05', topical)]:
    validate_split(rows)
    for field, previous in seen.items():
        values = ({row['code'] for row in rows if 'pair' in row} if field == 'pair_code'
                  else {row[field] for row in rows})
        if shared := values & previous:
            raise ValueError(f'{name} shares {field} across splits: {sorted(shared)}')
        previous.update(values)

    bits = ',\n'.join('  ' + json.dumps(row, ensure_ascii=False) for row in rows)
    payload = ('[\n' + bits + '\n]\n').encode('utf-8')
    path = out / f'{name}.json'
    if args.check:
        if not path.is_file() or path.read_bytes() != payload:
            parser.exit(1, f'{path} differs from the generator output\n')
    else:
        path.write_bytes(payload)
