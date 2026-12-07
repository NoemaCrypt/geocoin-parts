#!/usr/bin/env python3
"""Сборка клиентских документов GeoCoin Parts.

Два независимых документа (русский и испанский) собираются из HTML с общим
стилем, техническое приложение v3 — из Markdown:

    docs/proposal/ru.html + es.html + style.css  ->  GeoCoin-Parts-{ru,es}.pdf
    docs/GeoCoin-B2B-pharma-proposal-v3.md       ->  ...-v3.pdf + .docx

    python3 -m venv /tmp/docvenv
    /tmp/docvenv/bin/pip install pypandoc_binary weasyprint
    /tmp/docvenv/bin/python scripts/build-proposal.py            # всё
    /tmp/docvenv/bin/python scripts/build-proposal.py --only ru  # только русский

Для PDF нужны шрифты Manrope и Oswald (в репозитории они лежат как woff2 для
веб-панелей); в систему их ставят один раз:

    curl -LO https://raw.githubusercontent.com/google/fonts/main/ofl/manrope/Manrope%5Bwght%5D.ttf
    curl -LO https://raw.githubusercontent.com/google/fonts/main/ofl/oswald/Oswald%5Bwght%5D.ttf
    cp Manrope.ttf Oswald.ttf ~/.fonts/ && fc-cache -f ~/.fonts
"""

import argparse
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parent.parent
DOCS = ROOT / "docs"

COVER_RU = """**GEOCOIN B2B PLATFORM**

# B2B-платформа контроля фармацевтических поставок, защиты от фальсификата и расчётов

Учётный и финансовый контуры GeoCoin · эскроу, рассрочки, ретро-бонусы · мультиязычные панели

**Подготовлено:** NoemaCrypt · **Версия 3** — финансовый контур в EUR, пилотные геозоны Испании, брендирование Cantabria Labs · **Языки:** Русский / Español · Декабрь 2026

---

"""

PAGE_CSS = """
@page {
  size: A4; margin: 22mm 18mm 20mm 18mm;
  @top-left { content: "NoemaCrypt · GeoCoin"; font: 8pt "DejaVu Sans"; color: #8a8a8a; }
  @top-right { content: "B2B-платформа для фармацевтической отрасли"; font: 8pt "DejaVu Sans"; color: #8a8a8a; }
  @bottom-center { content: counter(page); font: 8pt "DejaVu Sans"; color: #8a8a8a; }
}
body { font-family: "DejaVu Serif", serif; font-size: 9.6pt; line-height: 1.45; color: #1d1d1d; }
h1 { font-family: "DejaVu Sans", sans-serif; font-size: 17pt; color: #7a5a12; page-break-before: always; margin: 0 0 6mm; }
h1:first-of-type { page-break-before: auto; }
h2 { font-family: "DejaVu Sans", sans-serif; font-size: 12.5pt; color: #1f1f1f; margin: 7mm 0 2.5mm; }
h3 { font-family: "DejaVu Sans", sans-serif; font-size: 10.6pt; margin: 5mm 0 2mm; }
table { border-collapse: collapse; width: 100%; font-size: 8.6pt; margin: 3mm 0; }
th, td { border: 0.4pt solid #cfc6b2; padding: 2pt 3pt; vertical-align: top; }
th { background: #f4efe3; text-align: left; }
blockquote { margin: 3mm 0; padding: 2.5mm 4mm; background: #faf7ef; border-left: 2pt solid #c9a44a; font-size: 9.2pt; }
figure { margin: 4mm 0 5mm; page-break-inside: avoid; text-align: center; }
figure img { width: 100%; max-width: 15.5cm; }
figure.small img { max-width: 8.5cm; }
figcaption { font-family: "DejaVu Sans", sans-serif; font-size: 8pt; color: #6a6a6a; margin-top: 1.5mm; }
code { font-family: "DejaVu Sans Mono", monospace; font-size: 8.4pt; background: #f4f1ea; }
ul, ol { margin: 1.5mm 0 1.5mm 5mm; }
"""

COVER_CSS = """
@page coverpage { margin: 0; }
.cover { page: coverpage; page-break-after: always; padding: 26mm 18mm; }
.cover .brand2 { font-family: "DejaVu Sans", sans-serif; letter-spacing: 1.2pt; font-size: 9pt; color: #c9a44a; border-bottom: 1.2pt solid #c9a44a; padding-bottom: 3mm; margin-bottom: 10mm; }
.cover .ctitle { page-break-before: auto; font-size: 20pt; line-height: 1.25; color: #1f1f1f; margin: 0 0 4mm; }
.cover .csub { font-size: 10pt; color: #6a6a6a; margin: 0 0 14mm; }
.cover .cmeta p { font-size: 9pt; margin: 1.5mm 0; }
.cover .cfoot { position: absolute; bottom: 22mm; font-size: 8.5pt; color: #8a8a8a; }
"""

COVER_HTML = """<div class="cover">
<div class="brand2">GEOCOIN&nbsp;&nbsp;B2B&nbsp;&nbsp;PLATFORM</div>
<h1 class="ctitle">B2B-платформа контроля фармацевтических поставок, защиты от фальсификата и расчётов</h1>
<p class="csub">Учётный и финансовый контуры GeoCoin · эскроу, рассрочки, ретро-бонусы · мультиязычные панели</p>
<div class="cmeta">
<p><b>Подготовлено:</b> NoemaCrypt</p>
<p><b>Версия 3</b> — финансовый контур в EUR, пилотные геозоны Испании, брендирование Cantabria Labs</p>
<p><b>Языки:</b> Русский / Español</p>
</div>
<div class="cfoot">NoemaCrypt · GeoCoin &nbsp;·&nbsp; Декабрь 2026</div>
</div>"""


def build_pdf(md: str, out: pathlib.Path) -> None:
    import markdown
    from weasyprint import HTML

    body = markdown.markdown('<style>%s</style>\n%s' % (PAGE_CSS, re.sub(r'\{[^}]*=\S*\}|\{:\s*[^}]*\}', '', md)),
                             extensions=['tables', 'attr_list', 'sane_lists', 'md_in_html'])

    def fig(m: re.Match) -> str:
        cls = ' class="small"' if 'label-sheet' in m.group(2) else ''
        return f'<figure{cls}><img src="{m.group(2)}" alt=""><figcaption>{m.group(1)}</figcaption></figure>'

    body = re.sub(r'<p><img alt="([^"]*)" src="([^"]+)"\s*/?></p>', fig, body)
    doc = ('<html lang="ru"><head><meta charset="utf-8"><style>%s</style></head>'
           '<body>%s%s</body></html>' % (COVER_CSS, COVER_HTML, body))
    HTML(string=doc, base_url=str(out.parent)).write_pdf(str(out))


def build_docx(md: str, out: pathlib.Path) -> None:
    import pypandoc

    pypandoc.convert_text(COVER_RU + md, 'docx', format='markdown+pipe_tables+implicit_figures',
                          outputfile=str(out),
                          extra_args=['--resource-path=' + str(out.parent),
                                      '--metadata', 'author=NoemaCrypt',
                                      '--metadata', 'lang=ru'])


def build_client_pdf(html: pathlib.Path, out: pathlib.Path) -> None:
    from weasyprint import HTML

    HTML(str(html), base_url=str(html.parent)).write_pdf(str(out))


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument('--only', choices=['ru', 'es', 'tech'], help='собрать один документ')
    ap.add_argument('--md', default=str(DOCS / 'GeoCoin-B2B-pharma-proposal-v3.md'))
    args = ap.parse_args()

    if args.only in (None, 'ru', 'es'):
        for lang, name in (('ru', 'GeoCoin-Parts-predlozhenie-RU.pdf'),
                           ('es', 'GeoCoin-Parts-propuesta-ES.pdf')):
            if args.only and args.only != lang:
                continue
            out = DOCS / name
            build_client_pdf(DOCS / 'proposal' / f'{lang}.html', out)
            print('built', out.name)

    if args.only in (None, 'tech'):
        src = pathlib.Path(args.md)
        md = src.read_text()
        stem = src.with_suffix('')
        build_pdf(md, stem.with_suffix('.pdf'))
        build_docx(md, stem.with_suffix('.docx'))
        print('built', stem.with_suffix('.pdf').name, '+', stem.with_suffix('.docx').name)


if __name__ == '__main__':
    main()
