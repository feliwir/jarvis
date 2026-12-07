#!/usr/bin/env bash
# Makes sample files of common formats in disk/samples, where the data
# disk is made from, to try the programs on (Files, Archives, the
# assistant): pictures (JPEG, PNG, BMP, GIF, WebP, TIFF, ICO, SVG), a PDF,
# texts (plain, Markdown, CSV, JSON, XML, HTML, a shell script), sound
# (WAV; MP3, Ogg and FLAC with ffmpeg) and a short video (with ffmpeg),
# and archives of them (ZIP, tar, tar.gz, tar.bz2, tar.xz; tar.zst with
# zstd, 7z with 7z).
#
# Everything is drawn or written here, nothing downloaded; the same files
# each time. Needs python3 with Pillow, zip and tar.
#
# The next `cargo run-x86` copies new files from disk/ onto the data disk
# (when no other machine has it open); they are in /mnt/data/samples.
# Files already on the disk are not replaced: delete target/disk-x86.img
# to make the disk again.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
samples="$root/disk/samples"
rm -rf "$samples"
mkdir -p "$samples"/{pictures,documents,sound,video,archives}
cd "$samples"

python3 - <<'EOF'
import json, math, struct, wave
from PIL import Image, ImageDraw, ImageFont

# A picture: a gradient sky, a sun and hills, 640x400.
w, h = 640, 400
img = Image.new("RGB", (w, h))
px = img.load()
for y in range(h):
    for x in range(w):
        px[x, y] = (40 + y * 80 // h, 90 + y * 100 // h, 200 - y * 60 // h)
d = ImageDraw.Draw(img)
d.ellipse((470, 50, 570, 150), fill=(255, 210, 80))
d.polygon([(0, 400), (0, 280), (160, 220), (340, 300), (500, 240), (640, 290), (640, 400)], fill=(40, 120, 60))
d.polygon([(0, 400), (0, 330), (220, 290), (420, 350), (640, 320), (640, 400)], fill=(30, 90, 45))
d.text((20, 16), "Jarvis sample picture", fill=(255, 255, 255), font=ImageFont.load_default(size=24))
img.save("pictures/landscape.jpg", quality=88)
img.save("pictures/landscape.png", optimize=True)
img.save("pictures/landscape.bmp")
img.save("pictures/landscape.webp", quality=85)
img.save("pictures/landscape.tiff", compression="tiff_lzw")
img.resize((160, 100)).save("pictures/thumbnail.jpg", quality=85)

# A transparent PNG, an animated GIF and an icon.
badge = Image.new("RGBA", (256, 256), (0, 0, 0, 0))
d = ImageDraw.Draw(badge)
d.rounded_rectangle((16, 16, 240, 240), radius=48, fill=(37, 99, 235, 255))
d.text((128, 128), "J", fill=(255, 255, 255, 255), font=ImageFont.load_default(size=140), anchor="mm")
badge.save("pictures/badge-transparent.png")
badge.save("pictures/badge.ico", sizes=[(16, 16), (32, 32), (64, 64)])
frames = []
for i in range(12):
    f = Image.new("P", (120, 120), 0)
    f.putpalette([15, 15, 20, 37, 99, 235] + [0] * 762)
    a = i * math.tau / 12
    x, y = 60 + 40 * math.cos(a), 60 + 40 * math.sin(a)
    ImageDraw.Draw(f).ellipse((x - 10, y - 10, x + 10, y + 10), fill=1)
    frames.append(f)
frames[0].save("pictures/spinner.gif", save_all=True, append_images=frames[1:], duration=80, loop=0)

with open("pictures/diagram.svg", "w") as f:
    f.write("""<svg xmlns="http://www.w3.org/2000/svg" width="320" height="160" viewBox="0 0 320 160">
  <rect width="320" height="160" fill="#0b0b10"/>
  <rect x="20" y="50" width="100" height="60" rx="8" fill="#2563eb"/>
  <rect x="200" y="50" width="100" height="60" rx="8" fill="#16a34a"/>
  <path d="M120 80 H200" stroke="#e4e4e7" stroke-width="3" marker-end="url(#a)"/>
  <defs><marker id="a" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto">
    <path d="M0,0 L8,4 L0,8 z" fill="#e4e4e7"/></marker></defs>
  <text x="70" y="85" fill="#fff" font-family="sans-serif" font-size="14" text-anchor="middle">program</text>
  <text x="250" y="85" fill="#fff" font-family="sans-serif" font-size="14" text-anchor="middle">server</text>
</svg>
""")

# A PDF of two pages, written by hand: text in Helvetica and a drawing.
def pdf(path, pages):
    objects = ["<< /Type /Catalog /Pages 2 0 R >>", None,
               "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    kids = []
    for content in pages:
        stream = content.encode("latin-1")
        objects.append(f"<< /Length {len(stream)} >>\nstream\n{content}\nendstream")
        objects.append(f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] "
                       f"/Resources << /Font << /F1 3 0 R >> >> /Contents {len(objects)} 0 R >>")
        kids.append(f"{len(objects)} 0 R")
    objects[1] = f"<< /Type /Pages /Kids [{' '.join(kids)}] /Count {len(kids)} >>"
    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for i, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += f"{i} 0 obj\n{body}\nendobj\n".encode("latin-1")
    xref = len(out)
    out += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
    for o in offsets:
        out += f"{o:010d} 00000 n \n".encode()
    out += f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
    open(path, "wb").write(out)

def text(lines, x=72, y=760, size=12, lead=18):
    s = f"BT /F1 {size} Tf {lead} TL {x} {y} Td\n"
    for line in lines:
        s += "(" + line.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)") + ") Tj T*\n"
    return s + "ET\n"

pdf("documents/report.pdf", [
    text(["Jarvis sample report"], size=22, y=770)
    + text(["This PDF was written by tools/make-samples.sh, to try the programs",
            "of Jarvis on. It has two pages: this text, and a chart on the next.",
            "",
            "Jarvis is a capability-based microkernel system: programs can only",
            "reach what they were given capabilities for."], y=720),
    text(["Page 2: a chart"], size=18, y=770)
    + "0.15 0.39 0.92 rg\n" + "".join(f"{100 + i * 70} 500 40 {h} re f\n" for i, h in enumerate([80, 140, 110, 190, 160]))
    + "0 0 0 RG 1 w 90 500 m 460 500 l S\n",
])

texts = {
    "documents/readme.txt": "This folder holds sample files of common formats, made by\ntools/make-samples.sh, to try the programs of Jarvis on.\n",
    "documents/notes.md": "# Notes\n\n- Pictures: JPEG, PNG, BMP, GIF, WebP, TIFF, ICO, SVG\n- Documents: PDF, text, Markdown, CSV, JSON, XML, HTML\n- Archives: ZIP, tar, 7z\n\n**Bold**, *italic* and `code`.\n",
    "documents/cities.csv": "city,country,population\nBerlin,Germany,3755251\nHamburg,Germany,1892122\nMunich,Germany,1512491\nVienna,Austria,2005760\nZurich,Switzerland,447082\n",
    "documents/settings.xml": '<?xml version="1.0" encoding="UTF-8"?>\n<settings>\n  <theme>dark</theme>\n  <language>en</language>\n  <font size="14">Inter</font>\n</settings>\n',
    "documents/page.html": "<!DOCTYPE html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>Sample page</title></head>\n<body>\n<h1>Sample page</h1>\n<p>A small HTML file, with a <a href=\"https://example.com/\">link</a>.</p>\n<ul><li>one</li><li>two</li></ul>\n</body>\n</html>\n",
    "documents/hello.sh": "#!/bin/sh\necho \"Hello from a sample script\"\n",
}
for path, body in texts.items():
    open(path, "w").write(body)
json.dump({"name": "Jarvis", "samples": True, "formats": ["jpg", "png", "bmp", "pdf", "zip"],
           "sizes": {"picture": [640, 400]}}, open("documents/data.json", "w"), indent=2)

# Two seconds of a chord, 16-bit mono at 22050 Hz.
rate = 22050
with wave.open("sound/chord.wav", "wb") as f:
    f.setnchannels(1); f.setsampwidth(2); f.setframerate(rate)
    f.writeframes(b"".join(
        struct.pack("<h", int(6000 * sum(math.sin(math.tau * hz * i / rate) for hz in (261.6, 329.6, 392.0))
                              * min(1, (2 * rate - i) / 2000)))
        for i in range(2 * rate)))
EOF
chmod +x documents/hello.sh

if command -v ffmpeg >/dev/null; then
    quiet=(-hide_banner -loglevel error -y)
    ffmpeg "${quiet[@]}" -i sound/chord.wav -b:a 96k sound/chord.mp3
    ffmpeg "${quiet[@]}" -i sound/chord.wav -c:a libvorbis -q:a 3 sound/chord.ogg
    ffmpeg "${quiet[@]}" -i sound/chord.wav sound/chord.flac
    ffmpeg "${quiet[@]}" -f lavfi -i testsrc=size=320x240:rate=25:duration=3 \
        -pix_fmt yuv420p -c:v libx264 -crf 30 video/test-pattern.mp4
else
    echo "make-samples: no ffmpeg; no MP3, Ogg, FLAC or video" >&2
fi

# Archives of the pictures and documents.
zip -qrX archives/samples.zip pictures documents
tar --sort=name --mtime=@0 --owner=0 --group=0 -cf archives/samples.tar pictures documents
gzip -9nc archives/samples.tar > archives/samples.tar.gz
bzip2 -9c archives/samples.tar > archives/samples.tar.bz2
xz -9c archives/samples.tar > archives/samples.tar.xz
if command -v zstd >/dev/null; then
    zstd -q -19 -c archives/samples.tar > archives/samples.tar.zst
fi
if command -v 7z >/dev/null; then
    7z a -bd -bso0 archives/samples.7z pictures documents
fi
gzip -9nc documents/notes.md > archives/notes.md.gz

find "$samples" -type f | sort | sed "s|$root/||"
du -sh "$samples" | cut -f1 | sed 's/^/make-samples: /'
