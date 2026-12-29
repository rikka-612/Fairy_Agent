"""Pack the offline exercises as one file, with the same recorded stimuli."""
from base64 import b64encode
from pathlib import Path
import json
import sys

root = Path(__file__).resolve().parent
output = Path(sys.argv[1])
page = (root / 'index.html').read_text(encoding='utf-8')
for name in ['lab', 'cases']:
    css = (root / (name + '.css')).read_text(encoding='utf-8')
    page = page.replace(f'<link rel="stylesheet" href="{name}.css">', f'<style>{css}</style>')
    script = (root / (name + '.js')).read_text(encoding='utf-8')
    if name == 'lab':
        media = {p.stem: 'data:audio/wav;base64,' + b64encode(p.read_bytes()).decode()
                 for p in sorted((root / 'speech').glob('*.wav'))}
        script = 'window.labAudio = ' + json.dumps(media) + ';\n' + script
    page = page.replace(f'<script src="{name}.js"></script>', f'<script>{script}</script>')
with output.open('x', encoding='utf-8') as f:
    f.write(page)
print(output)
