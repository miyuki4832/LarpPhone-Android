from pathlib import Path
from PIL import Image,ImageFont,ImageDraw
out=Path(__file__).parent
s=4
def p(*xy):return tuple(int(x*s) for x in xy)
img=Image.new('RGB',p(512,80),'#101827')
d=ImageDraw.Draw(img)
font=ImageFont.truetype('C:/Windows/Fonts/msyhbd.ttc',26*s)
for i,label in enumerate(['返回','退格','确认']):
 x=round((i+.5)*512/3)
 d.rounded_rectangle(p(x-78,9,x+78,71),radius=16*s,fill=['#233349','#293951','#176a57'][i])
 def line(pts):d.line([p(x+a,b) for a,b in pts],width=4*s,fill='#eef7ff',joint='curve')
 if i==0:
  line([(-32,28),(-45,40),(-32,52)])
  line([(-45,40),(-16,40)])
 if i==1:
  line([(-38,27),(-13,27),(-13,53),(-38,53),(-50,40),(-38,27)])
  line([(-34,34),(-22,46)])
  line([(-34,46),(-22,34)])
 if i==2:
  line([(-15,27),(-15,43),(-45,43)])
  line([(-34,32),(-45,43),(-34,54)])
 d.text(p(x+21,39),label,font=font,fill='#f7faff',anchor='mm')
img=img.resize((512,80),Image.Resampling.LANCZOS)
img.save(out/'controls.png')
(out/'controls.bgra').write_bytes(img.convert('RGBA').tobytes('raw','BGRA'))
