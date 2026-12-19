"""Offline drawing only. Uses invented data; never opens TieZ or a database."""
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

OUT = Path(__file__).parent
SCALE = 2
BG, CARD, LINE = '#111419', '#181d24', '#303844'
FG, MUTED, ACCENT = '#e8edf4', '#95a3b5', '#7b9bd1'
FONT = Path('C:/Windows/Fonts/msyh.ttc')
BOLD = Path('C:/Windows/Fonts/msyhbd.ttc')


class Drawing:
    def __init__(self, subtitle):
        self.im = Image.new('RGB', (402 * SCALE, 874 * SCALE), '#e8ecf1')
        self.d = ImageDraw.Draw(self.im)
        self.text(20, 12, '中文静态示意 · 非运行截图', 17, '#172434', True)
        self.text(20, 39, subtitle, 11, '#536174')
        self.box(20, 72, 362, 752, BG, '#36404c', 10)
        self.text(20, 839, '虚构数据 · 离线绘制 · 不能代替实际界面验收', 10, '#536174')

    def box(self, x, y, w, h, fill, line=None, r=6):
        self.d.rounded_rectangle(tuple(int(a * SCALE) for a in (x, y, x+w, y+h)), radius=r*SCALE, fill=fill, outline=line, width=SCALE)

    def text(self, x, y, value, size=12, color=FG, bold=False):
        font = ImageFont.truetype(str(BOLD if bold else FONT), int(size*SCALE))
        self.d.text((x*SCALE, y*SCALE), value, fill=color, font=font)

    def line(self, points, color=MUTED, width=1.3):
        self.d.line([(int(x*SCALE), int(y*SCALE)) for x, y in points], fill=color, width=max(1, int(width*SCALE)))

    def icon(self, x, y, kind, color=MUTED):
        if kind == 'close':
            self.line([(x+7,y+7),(x+18,y+18)],color)
            self.line([(x+7,y+18),(x+18,y+7)],color)
        elif kind == 'pin':
            self.line([(x+8,y+5),(x+17,y+5)],color)
            self.line([(x+10,y+5),(x+10,y+10),(x+7,y+15),(x+18,y+15),(x+15,y+10),(x+15,y+5)],color)
            self.line([(x+12,y+15),(x+12,y+21)],color)
        elif kind == 'more':
            for dx in (6,12,18): self.box(x+dx,y+12,1,1,color,r=1)
        elif kind == 'grip':
            for dx in (7, 13):
                for dy in (7, 12, 17): self.box(x+dx,y+dy,1,1,color,r=1)
        elif kind == 'open':
            self.line([(x+14,y+5),(x+21,y+5),(x+21,y+12)],color)
            self.line([(x+21,y+5),(x+10,y+16)],color)
            self.line([(x+10,y+7),(x+5,y+7),(x+5,y+21),(x+19,y+21),(x+19,y+16)],color)
        elif kind == 'back': self.line([(x+16,y+6),(x+10,y+12),(x+16,y+18)],color)
        elif kind == 'settings':
            self.line([(x+9,y+4),(x+16,y+4),(x+18,y+8),(x+21,y+12),(x+18,y+17),(x+16,y+21),(x+9,y+21),(x+6,y+17),(x+4,y+12),(x+6,y+8),(x+9,y+4)],color)
            self.d.ellipse((int((x+9)*SCALE),int((y+9)*SCALE),int((x+16)*SCALE),int((y+16)*SCALE)),outline=color,width=SCALE)

    def save(self, name): self.im.save(OUT/name)


def main_panel():
    p = Drawing('第二轮 · 文本 67 / 图片 145 / 等比图高 100')
    x,y = 20,72
    p.text(x+13,y+11,'TieZ',14,bold=True)
    for i,kind in enumerate(('pin','more','settings','close')): p.icon(x+232+i*29,y+6,kind)
    p.box(x+13,y+40,336,30,'#1d222a',LINE,8)
    p.d.ellipse(((x+25)*SCALE,(y+48)*SCALE,(x+34)*SCALE,(y+57)*SCALE),outline=MUTED,width=SCALE)
    p.line([(x+33,y+56),(x+37,y+60)])
    p.text(x+45,y+47,'搜索剪贴板…',12,MUTED)
    cx=x+13
    for label,w in [('全部',40),('文本',40),('富文本',52),('图片',40),('链接',40),('代码',40),('文件',40)]:
        p.box(cx,y+80,w,22,'#243349' if label=='全部' else CARD,r=10)
        p.text(cx+8,y+83,label,10,ACCENT if label=='全部' else MUTED)
        cx+=w+4
    p.text(x+13,y+109,'置顶  4  ·  收起',11,MUTED)
    base = p.im.copy()
    examples = [
        ('文本  演示编辑器','2天前','项目备忘：周五整理资料',True,0),
        ('链接  演示浏览器','1天前','https://example.invalid/notes',True,0),
        ('富文本  演示文档','3小时前','每一步都留一点思考时间。',True,0),
        ('文本  演示编辑器','1小时前','整理完成后，记得留出备份。',True,0),
        ('图片  演示画板','5分钟前','',False,1),
        ('图片  演示画板','2分钟前','',False,2),
        ('图片  演示画板','刚刚','',False,1),
    ]
    cy=y+133
    for i,(meta,when,title,pinned,image_kind) in enumerate(examples):
        height = 145 if image_kind else 67
        p.box(x+8,cy,346,height-4,'#242c37' if i==0 else CARD,ACCENT if i==0 else LINE,9)
        if pinned: p.icon(x+17,cy+1,'grip')
        p.text(x+(41 if pinned else 21),cy+8,meta,10,MUTED)
        p.icon(x+207,cy,'open');p.icon(x+237,cy,'pin',ACCENT if pinned else MUTED);p.icon(x+267,cy,'more')
        p.text(x+299,cy+8,when,9,MUTED)
        if image_kind == 1:
            p.box(x+21,cy+35,160,100,'#88a6c3',r=3)
            p.d.polygon([(int(a*SCALE),int(b*SCALE)) for a,b in [(x+22,cy+134),(x+71,cy+66),(x+110,cy+112),(x+149,cy+74),(x+180,cy+134)]],fill='#426b69')
        elif image_kind == 2:
            p.box(x+21,cy+35,54,100,'#284252',r=3)
            for j in range(5): p.box(x+27,cy+45+j*16,42,10,'#507386',r=2)
        else: p.text(x+21,cy+34,title,13)
        cy += height
    # Crop to the viewport; overscanned rows never paint into the annotation.
    clip = p.im.crop(((x+8)*SCALE,(y+133)*SCALE,(x+354)*SCALE,(y+727)*SCALE))
    p.im = base
    p.im.paste(clip,((x+8)*SCALE,(y+133)*SCALE))
    p.d = ImageDraw.Draw(p.im)
    p.box(x+357,y+136,2,205,'#536174',r=1)
    p.box(x+1,y+727,360,24,BG,r=0)
    p.text(x+9,y+733,'1/12 · 全部字段',9,MUTED)
    p.text(x+181,y+733,'↑↓ 选择 · Enter 粘贴 · 更多 ...',9,MUTED)
    p.save('main-panel-static.png')


def settings_home():
    p=Drawing('第二轮 · 同壳设置 · 标题与内容空白可拖动')
    x,y=20,72
    p.icon(x+9,y+6,'back');p.text(x+45,y+11,'设置',14,bold=True)
    p.icon(x+290,y+6,'pin');p.icon(x+321,y+6,'close')
    groups=[('常规设置','保存与启动习惯'),('剪贴板设置','采集、去重与粘贴'),('界面设置','主题、字号与个人预设'),('云端同步','WebDAV 与同步范围'),('局域网文件传输','接收服务与设备互传'),('表情与收藏','字符表情与本地收藏'),('桌面与更新','托盘、开机启动与通知'),('关于与快捷键','版本、操作帮助与数据位置'),('问题反馈','打开项目问题页面')]
    for i,(title,detail) in enumerate(groups):
        cy=y+50+i*62
        p.box(x+13,cy,336,54,CARD,LINE,11)
        p.text(x+25,cy+8,title,13,bold=True)
        p.text(x+25,cy+29,detail,11,MUTED)
        p.text(x+326,cy+16,'›',16,MUTED)
    p.text(x+111,y+635,'TieZ GPUI v0.4.0',11,MUTED)
    p.save('settings-home-static.png')


if __name__ == '__main__':
    main_panel()
    settings_home()
