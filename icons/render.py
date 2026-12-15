from pathlib import Path
from PIL import Image, ImageDraw, ImageFont
root=Path(__file__).parent
scale=4
sz=256*scale
for name, top, bottom in [('android',(36,202,143),(3,122,107)),('music',(255,86,75),(213,15,50)),('nhk',(44,79,151),(9,29,81))]:
 img=Image.new('RGBA',(sz,sz))
 d=ImageDraw.Draw(img)
 def pt(p):return tuple(int(i*scale) for i in p)
 for y in range(sz):
  v=y/(sz-1)
  d.line((0,y,sz,y),fill=tuple(round(x*(1-v)+y*v) for x,y in zip(top,bottom)))
 if name=='android':
  d.rounded_rectangle(pt((79,43,177,213)), radius=18*scale,outline='white',width=10*scale)
  d.rounded_rectangle(pt((112,187,144,194)),radius=3*scale,fill='white')
  for x in (101,132):
   for y in (83,114):
    d.rounded_rectangle(pt((x,y,x+23,y+23)),radius=6*scale,fill='white')
 elif name=='music':
  d.ellipse(pt((39,39,217,217)),outline=(255,157,147),width=scale*3)
  d.ellipse(pt((52,52,204,204)),outline=(255,123,119),width=scale*2)
  d.polygon([pt(p) for p in [(99,94),(175,75),(175,103),(99,122)]],fill='white')
  for x,y in [(99,161),(162,145)]:
   d.ellipse(pt((x-27,y-10,x+13,y+21)),fill='white')
   d.rectangle(pt((x,y-60,x+13,y+5)),fill='white')
 else:
  d.rounded_rectangle(pt((40,72,216,184)),radius=scale*14,fill='white')
  f=ImageFont.truetype('C:/Windows/Fonts/arialbd.ttf',67*scale)
  d.text(pt((128,121)), 'NHK', font=f, anchor='mm',fill=(17,48,114))
  d.rounded_rectangle(pt((61,153,195,163)),radius=5*scale,fill=(228,28,64))
 mask=Image.new('L',(sz,sz))
 ImageDraw.Draw(mask).ellipse(pt((6,6,250,250)),fill=255)
 img.putalpha(mask)
 img=img.resize((256,256),Image.Resampling.LANCZOS)
 img.save(root/(name+'.png'))
 (root/(name+'.rgba')).write_bytes(img.tobytes())
