"""Generate the public static pages from the same text shown offline."""
from html import escape
from pathlib import Path

root = Path(__file__).resolve().parents[1]
output = root.parent / 'docs/static/ios'
output.mkdir(parents=True, exist_ok=True)

for key, title, other, label in [
    ('Privacy', 'Privacy Policy', 'support', 'Help & Support'),
    ('Support', 'Help & Support', 'privacy', 'Privacy Policy'),
]:
    text = (root / f'PostGate/Resources/{key}.txt').read_text().strip()
    paragraphs = []
    for section in text.split('\n\n'):
        heading, body = section.split('\n', 1)
        paragraphs.append(f'<h2>{escape(heading)}</h2>\n<p>{escape(body)}</p>')
    sections = '\n'.join(paragraphs)
    (output / f'{key.lower()}.html').write_text(f'''<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>{escape(title)} · PostGate for iOS</title>
<style>
body {{ margin: auto; max-width: 42rem; padding: 2rem 1.25rem 4rem; font: 1rem/1.6 system-ui,sans-serif; color: #27272a; background: #fafafa; }}
header,footer {{ display: flex; align-items: center; justify-content: space-between; gap: 1rem; flex-wrap: wrap; }}
header {{ border-bottom: 1px solid #8886; padding-bottom: 1rem; }}
h1 {{ font-size: clamp(2rem, 6vw, 2.6rem); margin-bottom: 0; letter-spacing: -.03em; }}
h2 {{ font-size: 1.15rem; margin: 1.75rem 0 .25rem; }}
p {{ margin: 0; overflow-wrap: anywhere; }}
a {{ color: inherit; text-underline-offset: .2em; padding: .6rem 0; }}
footer {{ margin-top: 1.5rem; }}
@media (prefers-color-scheme: dark) {{ body {{ background: #18181b; color: #f4f4f5; }} }}
</style>
</head>
<body>
<header><strong><a href="/">PostGate</a> for iOS</strong><a href="/ios/{other}">{escape(label)}</a></header>
<main>
<h1>{escape(title)}</h1>
{sections}
</main>
<footer><a href="https://github.com/backrunner/postgate/issues" rel="noreferrer">PostGate Support on GitHub ↗</a></footer>
</body>
</html>
''')
