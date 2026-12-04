# Makes docs/media/social-preview.png (1280x640), the picture GitHub shows for links to the repo.
# Run from the repo root: python3 tools/make_social_preview.py (needs Pillow).
from PIL import Image, ImageDraw, ImageFont
W,H=1280,640
BG=(14,15,16); TEXT=(232,230,225); MUTED=(139,143,148); ACC=(255,122,26); BORDER=(42,45,49)
im=Image.new('RGB',(W,H),BG); d=ImageDraw.Draw(im)
F='crates/lanes/assets/fonts/'
sans=lambda s:ImageFont.truetype(F+'IBMPlexSans-SemiBold.ttf',s)
reg=lambda s:ImageFont.truetype(F+'IBMPlexSans-Regular.ttf',s)
mono=lambda s:ImageFont.truetype(F+'IBMPlexMono-Regular.ttf',s)
for x in range(0,W,40): d.line([(x,0),(x,H)],fill=(18,19,21))
for y in range(0,H,40): d.line([(0,y),(W,y)],fill=(18,19,21))
logo=Image.open('crates/lanes/assets/logo-512.png').convert('RGBA').resize((88,88),Image.LANCZOS)
im.paste(logo,(72,100),logo)
d.text((180,106),'Lanes',font=sans(64),fill=TEXT)
d.text((72,232),'Your PCs, side by side.',font=sans(44),fill=TEXT)
for i,l in enumerate(['Low-latency remote desktop between your','own PCs and Macs on the local network.']):
    d.text((72,300+i*38),l,font=reg(28),fill=MUTED)
x=72;y=420
for t in ['LOW LATENCY','VIRTUAL SCREENS','MIC + CAMERA','NO ACCOUNT']:
    w=d.textlength(t,font=mono(16))+24
    d.rectangle([x,y,x+w,y+36],outline=BORDER,width=2)
    d.text((x+12,y+8),t,font=mono(16),fill=ACC if t=='LOW LATENCY' else TEXT)
    x+=w+12
d.text((72,540),'Open source · Rust · Windows and macOS',font=mono(20),fill=MUTED)
d.rectangle([0,H-6,W,H],fill=ACC)
shot=Image.open('docs/screenshots/lanes.png').convert('RGB')
sw=560; sh=int(shot.height*sw/shot.width)
shot=shot.resize((sw,sh),Image.LANCZOS)
sx,sy=W-sw-60,(H-sh)//2-6
d.rectangle([sx-2,sy-2,sx+sw+1,sy+sh+1],outline=(70,74,79),width=2)
im.paste(shot,(sx,sy))
im.save('docs/media/social-preview.png',optimize=True)
