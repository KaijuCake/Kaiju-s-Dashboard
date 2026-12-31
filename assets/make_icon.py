"""Regenerate the dashboard's multi-size icon; runtime/build do not require Python."""
from pathlib import Path
from PIL import Image, ImageDraw

root = Path(__file__).resolve().parent
s = 4
im = Image.new("RGBA", (256*s, 256*s))
d = ImageDraw.Draw(im)
def rr(box, radius, *, fill, outline=None, width=1):
    d.rounded_rectangle(tuple(int(x*s) for x in box), radius=int(radius*s), fill=fill, outline=outline, width=width*s)
def line(points, fill, width):
    d.line([(int(x*s),int(y*s)) for x,y in points], fill=fill, width=int(width*s), joint="curve")

rr((9,9,247,247), 48, fill="#0b1524", outline="#304b62", width=6)
# Connected screens: a portrait side screen, a main widescreen and a tray of
# activity below. Strong silhouettes remain distinct at notification-area size.
rr((27,63,100,184), 10, fill="#163442", outline="#76e0e7", width=10)
rr((107,45,228,151), 12, fill="#173642", outline="#76e0e7", width=10)
line([(140,171),(195,171)],"#76e0e7",10)
line([(167,151),(167,171)],"#76e0e7",10)
line([(124,121),(145,101),(161,117),(186,83),(212,94)],"#b5ed7a",9)
# One small bright primary indicator.
rr((44,85,82,95), 4, fill="#b5ed7a")
rr((43,112,84,122), 4, fill="#44788b")
rr((43,139,84,149), 4, fill="#44788b")
rr((51,204,205,220), 8, fill="#304b62")
im = im.resize((256,256), Image.Resampling.LANCZOS)
im.save(root/"dashboard.ico", format="ICO", sizes=[(16,16),(20,20),(24,24),(32,32),(40,40),(48,48),(64,64),(128,128),(256,256)])
