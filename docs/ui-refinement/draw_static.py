"""Offline drawing only. Uses invented data; never opens TieZ or a database."""
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

OUT = Path(__file__).parent
SCALE = 2
BG, CARD, LINE = '#111419', '#171b21', '#2d323a'
FG, MUTED, ACCENT = '#e8edf4', '#95a3b5', '#60a5fa'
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
        # Paint in a transparent 26-unit icon box, then fit to the source's
        # 15-unit header glyph. This is an offline illustration, not GPUI.
        before = self.im
        self.im = Image.new('RGBA', before.size, (0, 0, 0, 0))
        self.d = ImageDraw.Draw(self.im)
        self._icon(x, y, kind, color)
        glyph = self.im.crop((int(x*SCALE),int(y*SCALE),int((x+26)*SCALE),int((y+26)*SCALE)))
        glyph = glyph.resize((15*SCALE,15*SCALE),Image.Resampling.LANCZOS)
        self.im = before
        self.im.paste(glyph,(int((x+5.5)*SCALE),int((y+5.5)*SCALE)),glyph)
        self.d = ImageDraw.Draw(self.im)

    def _icon(self, x, y, kind, color=MUTED):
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
        elif kind == 'trash':
            self.line([(x+6,y+7),(x+19,y+7)],color)
            self.line([(x+8,y+7),(x+9,y+21),(x+17,y+21),(x+18,y+7)],color)
            self.line([(x+10,y+6),(x+10,y+4),(x+15,y+4),(x+15,y+6)],color)
            self.line([(x+11,y+10),(x+11,y+17)],color)
            self.line([(x+15,y+10),(x+15,y+17)],color)
        elif kind == 'tag':
            self.line([(x+5,y+5),(x+13,y+5),(x+21,y+13),(x+13,y+21),(x+5,y+13),(x+5,y+5)],color)
            self.box(x+8,y+8,2,2,color,r=1)
        elif kind == 'smile':
            self.d.ellipse(((x+4)*SCALE,(y+4)*SCALE,(x+21)*SCALE,(y+21)*SCALE),outline=color,width=SCALE)
            for dx in (9,16): self.box(x+dx,y+9,1,1,color,r=1)
            self.line([(x+8,y+14),(x+10,y+17),(x+15,y+17),(x+18,y+14)],color)
        elif kind in ('text', 'detail', 'copy'):
            self.line([(x+6,y+3),(x+15,y+3),(x+20,y+8),(x+20,y+22),(x+6,y+22),(x+6,y+3)],color)
            for dy in (10,14,18): self.line([(x+9,y+dy),(x+17,y+dy)],color)
        elif kind == 'image':
            self.box(x+4,y+4,18,18,None,color,2)
            self.line([(x+5,y+20),(x+11,y+12),(x+15,y+16),(x+18,y+12),(x+21,y+17)],color)
            self.box(x+8,y+8,2,2,color,r=1)
        elif kind == 'scan':
            for dx,dy,ex,ey in [(4,9,4,4),(4,4,9,4),(17,4,22,4),(22,4,22,9),(4,17,4,22),(4,22,9,22),(17,22,22,22),(22,22,22,17)]:
                self.line([(x+dx,y+dy),(x+ex,y+ey)],color)
        elif kind == 'feedback':
            self.line([(x+4,y+4),(x+22,y+4),(x+22,y+17),(x+10,y+17),(x+4,y+22),(x+4,y+4)],color)
        elif kind == 'reset':
            self.d.arc(((x+4)*SCALE,(y+4)*SCALE,(x+22)*SCALE,(y+22)*SCALE),210,520,fill=color,width=SCALE)
            self.line([(x+4,y+3),(x+4,y+10),(x+11,y+10)],color)

    def save(self, name): self.im.save(OUT/name)


def main_panel():
    p = Drawing('第三轮 · 原版 362×752 布局 · 全部内容均为虚构')
    x,y = 20,72
    p.text(x+13,y+11,'TieZ',14,bold=True)
    for i,kind in enumerate(('pin','trash','tag','smile','settings','close')):
        p.box(x+183+i*28,y+8,26,26,'#1d222a',r=6)
        p.icon(x+183+i*28,y+8,kind,FG)
    p.box(x+13,y+40,336,30,'#1d222a',LINE,8)
    p.d.ellipse(((x+25)*SCALE,(y+48)*SCALE,(x+34)*SCALE,(y+57)*SCALE),outline=MUTED,width=SCALE)
    p.line([(x+33,y+56),(x+37,y+60)])
    p.text(x+45,y+47,'搜索剪贴板…',12,MUTED)
    cx=x+13
    for label,w in [('全部',40),('文本',40),('图片',40),('文件',40),('URL',40),('代码',40),('视频',40)]:
        p.box(cx,y+80,w,20,ACCENT if label=='全部' else BG,LINE,10)
        p.text(cx+8,y+82,label,10,'#08111e' if label=='全部' else MUTED)
        cx+=w+4
    p.line([(x+13,y+115),(x+17,y+119),(x+21,y+115)])
    p.text(x+28,y+110,'置顶',11,MUTED)
    p.box(x+56,y+111,17,15,'#1e3047',r=8); p.text(x+61,y+111,'4',9,ACCENT)
    base = p.im.copy()
    examples = [
        ('text','2天前','项目备忘：周五整理资料',True,0),
        ('text','1天前','https://example.invalid/notes',True,0),
        ('text','3小时前','每一步都留一点思考时间。',True,0),
        ('text','1小时前','整理完成后，记得留出备份。',True,0),
        ('image','5分钟前','',False,1),
        ('image','<1分钟','',False,2),
        ('image','<1分钟','',False,1),
    ]
    cy=y+136
    for i,(meta,when,title,pinned,image_kind) in enumerate(examples):
        height = 145 if image_kind else 67
        p.box(x+4,cy,354,height-4,'#25292f' if i==0 else CARD,ACCENT if i==0 else LINE,9)
        if pinned: p.icon(x+11,cy+1,'grip')
        p.icon(x+(30 if pinned else 10),cy+1,meta)
        # Smaller card icons are drawn at the same approximate hitbox centers.
        kinds = ['copy','detail','pin','tag','close','more'] if not image_kind else ['detail','pin','tag','scan','close','more']
        for j, kind in enumerate(kinds):
            before = p.im.copy()
            p.icon(x+166+j*22,cy+3,kind,ACCENT if kind=='pin' and pinned else MUTED)
            crop = p.im.crop(((x+166+j*22)*SCALE,(cy+3)*SCALE,(x+192+j*22)*SCALE,(cy+29)*SCALE)).resize((16*SCALE,16*SCALE),Image.Resampling.LANCZOS)
            p.im = before; p.d=ImageDraw.Draw(p.im)
            p.im.paste(crop,((x+166+j*22)*SCALE,(cy+5)*SCALE))
        p.text(x+305,cy+8,when,9,MUTED)
        if image_kind == 1:
            p.box(x+17,cy+35,160,100,'#88a6c3',r=3)
            p.d.polygon([(int(a*SCALE),int(b*SCALE)) for a,b in [(x+22,cy+134),(x+71,cy+66),(x+110,cy+112),(x+149,cy+74),(x+180,cy+134)]],fill='#426b69')
        elif image_kind == 2:
            p.box(x+17,cy+35,54,100,'#284252',r=3)
            for j in range(5): p.box(x+27,cy+45+j*16,42,10,'#507386',r=2)
        else: p.text(x+17,cy+34,title,13)
        cy += height
    # Crop to the viewport; overscanned rows never paint into the annotation.
    clip = p.im.crop(((x+4)*SCALE,(y+136)*SCALE,(x+358)*SCALE,(y+745)*SCALE))
    p.im = base
    p.im.paste(clip,((x+4)*SCALE,(y+136)*SCALE))
    p.d = ImageDraw.Draw(p.im)
    p.box(x+359,y+112,2,205,'#536174',r=1)
    p.save('main-panel-static.png')


def settings_home():
    p=Drawing('第三轮 · 同壳设置 · 未迁移功能进入明确差异说明')
    x,y=20,72
    p.icon(x+9,y+6,'back');p.text(x+45,y+11,'设置',14,bold=True)
    p.icon(x+290,y+6,'pin');p.icon(x+321,y+6,'close')
    groups=[('常规设置',''),('剪贴板设置',''),('界面设置',''),('验证码同步（MQTT）',''),('云端同步  Beta',''),('AI 助手设置',''),('局域网文件传输',''),('默认打开程序',''),('数据管理',''),('高级设置','应用策略、技术信息记录、正则替换清洗的迁移情况')]
    for i,(title,detail) in enumerate(groups):
        cy=y+58+i*54
        p.box(x+8,cy,346,78 if detail else 44,CARD,LINE,10)
        p.text(x+21,cy+(12 if not detail else 10),title,13,bold=True)
        if detail:
            p.text(x+21,cy+33,'应用策略、技术信息记录、',11,MUTED)
            p.text(x+21,cy+49,'正则替换清洗的迁移情况',11,MUTED)
        p.text(x+329,cy+12,'›',16,FG)
    for bx,bw,kind,label in [(49,110,'feedback','问题反馈'),(171,136,'reset','恢复初始设置')]:
        p.box(x+bx,y+656,bw,40,CARD,LINE,10)
        p.icon(x+bx+8,y+664,kind,FG)
        p.text(x+bx+35,y+667,label,12,bold=True)
    p.text(x+134,y+720,'TieZ v0.4.0',11,MUTED)
    p.box(x+358,y+46,2,490,'#536174',r=1)
    p.save('settings-home-static.png')


if __name__ == '__main__':
    main_panel()
    settings_home()
