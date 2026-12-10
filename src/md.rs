//! Markdown impaginato in un PDF A4, così vista, selezione, stampa e salvataggio sono quelli
//! dei PDF. Solo i font standard (Helvetica e Courier in WinAnsi): nulla da incorporare.
// ponytail: le immagini compaiono come descrizione e i link non sono cliccabili.

use lopdf::{Document, Object, Stream, dictionary};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::pdf::{BOLD, REGULAR, Res, hex_string, text_width};

const PAGE: (f32, f32) = (595.0, 842.0); // A4
const MARGIN: f32 = 56.0;
const BODY: f32 = 11.0;
const CODE: f32 = 9.0;
/// Rientro di un livello di elenco o di citazione.
const INDENT: f32 = 18.0;
/// Spazio tra il bordo di una cella e il testo.
const CELL: f32 = 4.0;
const FONTS: [&str; 6] = ["Helvetica", "Helvetica-Bold", "Helvetica-Oblique", "Helvetica-BoldOblique", "Courier", "Courier-Bold"];

#[derive(Clone, Copy, Default, PartialEq)]
struct Style {
    bold: bool,
    italic: bool,
    code: bool,
    link: bool,
    strike: bool,
}

impl Style {
    fn font(self) -> usize {
        if self.code { 4 + self.bold as usize } else { self.bold as usize + 2 * self.italic as usize }
    }

    fn width(self, s: &str, size: f32) -> f32 {
        if self.code { s.chars().count() as f32 * size * 0.6 } else { text_width(s, if self.bold { &BOLD } else { &REGULAR }, size) }
    }
}

type Spans = Vec<(String, Style)>;

/// I simboli comuni che WinAnsi non ha diventano il loro equivalente leggibile.
fn plain(c: char) -> Option<&'static str> {
    Some(match c {
        '→' => "->",
        '←' => "<-",
        '↔' => "<->",
        '⇒' => "=>",
        '≤' => "<=",
        '≥' => ">=",
        '≠' => "!=",
        '✓' | '✔' | '✅' => "[x]",
        '✗' | '✘' | '❌' => "[ ]",
        '─' | '━' | '═' => "-",
        '│' | '┃' | '║' => "|",
        '┌' | '┐' | '└' | '┘' | '├' | '┤' | '┬' | '┴' | '┼' => "+",
        '\t' => "    ",
        '\u{fe0f}' => "",
        _ => return None,
    })
}

fn clean(s: &str) -> String {
    s.chars().map(|c| plain(c).map_or_else(|| c.to_string(), String::from)).collect()
}

/// Spezza i pezzi in righe larghe al massimo `max`, andando a capo tra le parole; una parola
/// più lunga della riga (o una riga di codice) si spezza dove capita. '\n' va a capo.
fn wrap(spans: &[(String, Style)], max: f32, size: f32) -> Vec<Spans> {
    let mut lines: Vec<Spans> = vec![vec![]];
    let mut used = 0.0;
    for (text, style) in spans {
        for word in clean(text).split_inclusive([' ', '\n']) {
            let (word, broken) = word.strip_suffix('\n').map_or((word, false), |w| (w, true));
            let fits = |w: f32, used: f32| used + w <= max;
            if used > 0.0 && !fits(style.width(word.trim_end(), size), used) {
                lines.push(vec![]);
                used = 0.0;
            }
            let mut piece = String::new();
            for c in word.chars() {
                piece.push(c);
                if piece.chars().count() > 1 && c != ' ' && !fits(style.width(&piece, size), used) {
                    piece.pop();
                    lines.last_mut().unwrap().push((std::mem::take(&mut piece), *style));
                    lines.push(vec![]);
                    used = 0.0;
                    piece.push(c);
                }
            }
            used += style.width(&piece, size);
            match lines.last_mut().unwrap().last_mut() {
                Some((last, s)) if *s == *style => *last += &piece,
                _ if !piece.is_empty() => lines.last_mut().unwrap().push((piece, *style)),
                _ => {}
            }
            if broken {
                lines.push(vec![]);
                used = 0.0;
            }
        }
    }
    if lines.len() > 1 && lines.last().is_some_and(Vec::is_empty) {
        lines.pop();
    }
    lines
}

/// Le pagine in costruzione: gli operatori PDF di ciascuna e l'altezza raggiunta.
struct Pages {
    done: Vec<String>,
    ops: String,
    y: f32,
}

impl Pages {
    /// Va alla pagina nuova se `h` punti non stanno più in questa.
    fn room(&mut self, h: f32) {
        if self.y - h < MARGIN && self.y < PAGE.1 - MARGIN {
            self.done.push(std::mem::take(&mut self.ops));
            self.y = PAGE.1 - MARGIN;
        }
    }

    fn rect(&mut self, gray: f32, x: f32, y: f32, w: f32, h: f32) {
        self.ops += &format!("{gray} g {x:.2} {y:.2} {w:.2} {h:.2} re f\n");
    }

    /// Una riga di testo con la linea di base in `y`.
    fn text(&mut self, line: &[(String, Style)], mut x: f32, y: f32, size: f32) {
        for (s, style) in line {
            let w = style.width(s, size);
            let color = if style.link { "0.1 0.35 0.75" } else { "0 0 0" };
            self.ops += &format!("{color} rg BT /F{} {size} Tf {x:.2} {y:.2} Td {} Tj ET\n", style.font(), hex_string(s));
            for (on, dy) in [(style.link, -1.5), (style.strike, size * 0.3)] {
                if on {
                    self.ops += &format!("{color} rg {x:.2} {:.2} {w:.2} 0.6 re f\n", y + dy);
                }
            }
            x += w;
        }
    }
}

struct Layout {
    pages: Pages,
    /// Il testo senza formattazione, per "Salva come testo".
    text: String,
    spans: Spans,
    style: Style,
    heading: usize,
    /// Elenchi aperti: il prossimo numero, o None per quelli puntati.
    lists: Vec<Option<u64>>,
    /// Punto o numero da mettere davanti al prossimo blocco.
    marker: Option<String>,
    quote: usize,
    table: Vec<Vec<Spans>>,
}

impl Layout {
    fn push(&mut self, s: &str) {
        self.spans.push((s.into(), self.style));
    }

    fn left(&self) -> f32 {
        MARGIN + (self.lists.len() + self.quote) as f32 * INDENT
    }

    /// Barre delle citazioni accanto a una riga alta `h`.
    fn bars(&mut self, h: f32) {
        for k in 0..self.quote {
            self.pages.rect(0.75, MARGIN + (self.lists.len() + k) as f32 * INDENT + 4.0, self.pages.y, 2.5, h);
        }
    }

    /// Impagina il testo raccolto finora come un blocco, seguito da `gap` punti.
    fn flush(&mut self, gap: f32, code: bool) {
        let spans = std::mem::take(&mut self.spans);
        if spans.is_empty() {
            return;
        }
        let size = if code { CODE } else { [BODY, 22.0, 17.0, 14.0, 12.0, BODY, BODY][self.heading] };
        let lead = size * 1.4;
        let left = self.left();
        let pad = if code { 6.0 } else { 0.0 };
        let width = (PAGE.0 - MARGIN - left - 2.0 * pad).max(100.0);
        let lines = wrap(&spans, width, size);
        // Un titolo non resta da solo in fondo alla pagina.
        self.pages.room(if self.heading > 0 { lines.len() as f32 * lead + 3.0 * BODY * 1.4 } else { lead });
        let marker = self.marker.take();

        let indent = "  ".repeat(self.lists.len().saturating_sub(1));
        let body: String = spans.iter().map(|(s, _)| s.as_str()).collect();
        let first = marker.as_ref().map_or_else(String::new, |m| format!("{m} "));
        self.text += &format!("{indent}{first}{}\n", body.trim_end().replace('\n', &format!("\n{indent}")));
        if gap >= 8.0 {
            self.text.push('\n');
        }

        for (k, line) in lines.iter().enumerate() {
            self.pages.room(lead);
            self.pages.y -= lead;
            let y = self.pages.y;
            if code {
                self.pages.rect(0.94, left, y, width + 2.0 * pad, lead);
            }
            self.bars(lead);
            if k == 0 && let Some(m) = &marker {
                let m = if m.starts_with('-') { "•" } else { m };
                let x = left - Style::default().width(m, size) - 5.0;
                self.pages.text(&[(m.into(), Style::default())], x, y + size * 0.35, size);
            }
            self.pages.text(line, left + pad, y + size * 0.35, size);
        }
        if self.heading == 1 || self.heading == 2 {
            self.pages.rect(0.8, left, self.pages.y - 2.0, width, 0.7);
        }
        self.pages.y -= gap;
    }

    fn draw_table(&mut self) {
        let rows = std::mem::take(&mut self.table);
        let n = rows.iter().map(Vec::len).max().unwrap_or(0);
        if n == 0 {
            return;
        }
        let left = self.left();
        let avail = PAGE.0 - MARGIN - left;
        // Larghezza naturale di ogni colonna; se non ci stanno, quelle strette restano intere
        // e le altre si dividono il resto in proporzione.
        let natural: Vec<f32> = (0..n)
            .map(|c| rows.iter().filter_map(|r| r.get(c)).map(|cell| cell.iter().map(|(s, st)| st.width(&clean(s), BODY)).sum::<f32>() + 2.0 * CELL + 1.0).fold(24.0, f32::max))
            .collect();
        let mut widths = natural.clone();
        if natural.iter().sum::<f32>() > avail {
            let fair = avail / n as f32;
            let small: f32 = natural.iter().filter(|&&w| w <= fair).sum();
            let large: f32 = natural.iter().filter(|&&w| w > fair).sum();
            widths.iter_mut().filter(|w| **w > fair).for_each(|w| *w *= (avail - small) / large);
        }
        let lead = BODY * 1.4;
        let total: f32 = widths.iter().sum();
        for (r, row) in rows.iter().enumerate() {
            let cells: Vec<Vec<Spans>> = row.iter().zip(&widths).map(|(cell, w)| wrap(cell, w - 2.0 * CELL, BODY)).collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or(1);
            self.pages.room(lead + 4.0);
            self.pages.rect(0.7, left, self.pages.y, total, 0.5);
            // Riga di testo per riga di testo: una riga di tabella lunga continua a pagina nuova.
            for k in 0..height {
                let extra = if k + 1 == height { 4.0 } else { 0.0 };
                self.pages.room(lead + extra);
                self.pages.y -= lead + extra;
                let y = self.pages.y;
                if r == 0 {
                    self.pages.rect(0.93, left, y, total, lead + extra);
                }
                let mut x = left;
                for (c, w) in widths.iter().enumerate() {
                    self.pages.rect(0.7, x, y, 0.5, lead + extra);
                    if let Some(line) = cells.get(c).and_then(|l| l.get(k)) {
                        self.pages.text(line, x + CELL, y + extra + BODY * 0.35, BODY);
                    }
                    x += w;
                }
                self.pages.rect(0.7, x, y, 0.5, lead + extra);
            }
            self.pages.rect(0.7, left, self.pages.y, total, 0.5);
            let cell = |c: &Spans| c.iter().map(|(s, _)| s.as_str()).collect::<String>();
            self.text += &format!("{}\n", row.iter().map(cell).collect::<Vec<_>>().join("\t"));
        }
        self.text.push('\n');
        self.pages.y -= 10.0;
    }
}

/// Il testo di un blocco HTML: senza tag e commenti.
fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        out += &rest[..i];
        let end = if rest[i..].starts_with("<!--") { "-->" } else { ">" };
        let Some(j) = rest[i..].find(end) else { break };
        if rest[i..].starts_with("<br") {
            out.push('\n');
        }
        rest = &rest[i + j + end.len()..];
    }
    out + rest
}

/// Da Markdown a (PDF, testo semplice).
pub fn render(src: &str) -> Res<(Vec<u8>, String)> {
    let mut l = Layout {
        pages: Pages { done: vec![], ops: String::new(), y: PAGE.1 - MARGIN },
        text: String::new(),
        spans: vec![],
        style: Style::default(),
        heading: 0,
        lists: vec![],
        marker: None,
        quote: 0,
        table: vec![],
    };
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut html = String::new();
    for event in Parser::new_ext(src.trim_start_matches('\u{feff}'), options) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => l.flush(3.0, false),
                Tag::Heading { level, .. } => {
                    l.flush(3.0, false);
                    (l.heading, l.style.bold) = (level as usize, true);
                    l.pages.y -= 6.0;
                }
                Tag::BlockQuote(_) => {
                    l.flush(3.0, false);
                    l.quote += 1;
                }
                // L'intestazione YAML si mostra come codice.
                Tag::CodeBlock(_) | Tag::MetadataBlock(_) => {
                    l.flush(3.0, false);
                    l.style.code = true;
                }
                Tag::List(start) => {
                    l.flush(3.0, false);
                    l.lists.push(start);
                }
                Tag::Item => {
                    l.marker = Some(match l.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}.", *n - 1)
                        }
                        _ => "-".into(),
                    });
                }
                Tag::Table(_) => l.flush(8.0, false),
                Tag::TableHead => {
                    l.table.push(vec![]);
                    l.style.bold = true;
                }
                Tag::TableRow => l.table.push(vec![]),
                Tag::Emphasis => l.style.italic = true,
                Tag::Strong => l.style.bold = true,
                Tag::Strikethrough => l.style.strike = true,
                Tag::Link { .. } => l.style.link = true,
                Tag::Image { .. } => l.push("[immagine: "),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => l.flush(8.0, false),
                TagEnd::Heading(_) => {
                    l.flush(8.0, false);
                    (l.heading, l.style.bold) = (0, false);
                }
                TagEnd::BlockQuote(_) => {
                    l.flush(8.0, false);
                    l.quote -= 1;
                }
                TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => {
                    // L'a capo finale non è una riga in più.
                    if let Some((s, _)) = l.spans.last_mut() {
                        s.truncate(s.trim_end_matches('\n').len());
                    }
                    l.flush(8.0, true);
                    l.style.code = false;
                }
                TagEnd::Item => {
                    // Voce vuota: resta almeno il punto.
                    if l.marker.is_some() && l.spans.is_empty() {
                        l.push(" ");
                    }
                    l.flush(3.0, false);
                }
                TagEnd::List(_) => {
                    l.lists.pop();
                    if l.lists.is_empty() {
                        l.pages.y -= 5.0;
                        l.text.push('\n');
                    }
                }
                TagEnd::TableCell => {
                    let cell = std::mem::take(&mut l.spans);
                    if let Some(row) = l.table.last_mut() {
                        row.push(cell);
                    }
                }
                TagEnd::TableHead => l.style.bold = false,
                TagEnd::Table => l.draw_table(),
                TagEnd::HtmlBlock => {
                    let text = strip_tags(&std::mem::take(&mut html));
                    if !text.trim().is_empty() {
                        l.push(text.trim());
                        l.flush(8.0, false);
                    }
                }
                TagEnd::Emphasis => l.style.italic = false,
                TagEnd::Strong => l.style.bold = l.heading > 0,
                TagEnd::Strikethrough => l.style.strike = false,
                TagEnd::Link => l.style.link = false,
                TagEnd::Image => l.push("]"),
                _ => {}
            },
            Event::Text(t) => l.push(&t),
            Event::Code(t) => {
                l.style.code = true;
                l.push(&t);
                l.style.code = false;
            }
            Event::Html(t) => html += &t,
            Event::InlineHtml(t) if t.starts_with("<br") => l.push("\n"),
            Event::SoftBreak => l.push(" "),
            Event::HardBreak => l.push("\n"),
            Event::TaskListMarker(done) => l.push(if done { "[x] " } else { "[ ] " }),
            Event::Rule => {
                l.flush(3.0, false);
                l.pages.room(16.0);
                l.pages.y -= 16.0;
                l.pages.rect(0.7, MARGIN, l.pages.y + 8.0, PAGE.0 - 2.0 * MARGIN, 0.8);
                l.text += "----------\n\n";
            }
            _ => {}
        }
    }
    l.flush(0.0, false);
    let text = format!("{}\n", l.text.trim_end());
    l.pages.done.push(l.pages.ops);
    Ok((assemble(l.pages.done)?, text))
}

fn assemble(contents: Vec<String>) -> Res<Vec<u8>> {
    let mut doc = Document::with_version("1.5");
    let root = doc.new_object_id();
    let mut fonts = lopdf::Dictionary::new();
    for (i, name) in FONTS.iter().enumerate() {
        let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => *name, "Encoding" => "WinAnsiEncoding" });
        fonts.set(format!("F{i}"), font);
    }
    let resources = doc.add_object(dictionary! { "Font" => fonts });
    let kids: Vec<Object> = contents
        .into_iter()
        .map(|ops| {
            let mut stream = Stream::new(lopdf::Dictionary::new(), ops.into_bytes());
            let _ = stream.compress(); // se fallisce resta non compresso, comunque valido
            let stream = doc.add_object(stream);
            let media = vec![0.into(), 0.into(), PAGE.0.into(), PAGE.1.into()];
            doc.add_object(dictionary! { "Type" => "Page", "Parent" => root, "MediaBox" => media, "Resources" => resources, "Contents" => stream }).into()
        })
        .collect();
    let count = kids.len() as i64;
    doc.objects.insert(root, dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }.into());
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
    doc.trailer.set("Root", catalog);
    let mut out = vec![];
    doc.save_to(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use crate::pdf::{Doc, text_of};

    #[test]
    fn markdown_to_pdf_and_text() {
        let src = "# Titolo — prova\n\nUn **grassetto** e `codice` → fine.\n\n- uno\n- [x] due\n  1. tre\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```\nlet x = 1;\n```\n<!-- nascosto -->\n";
        let (pdf, text) = super::render(src).unwrap();
        assert_eq!(text, "Titolo — prova\n\nUn grassetto e codice → fine.\n\n- uno\n- [x] due\n  1. tre\n\na\tb\n1\t2\n\nlet x = 1;\n");
        let shown = text_of(&Doc::from_bytes(&pdf).unwrap().chars(0));
        for part in ["Titolo — prova", "Un grassetto e codice -> fine.", "tre", "let x = 1;"] {
            assert!(shown.contains(part), "manca {part:?} in {shown:?}");
        }
        assert!(!shown.contains("nascosto"));
    }

    #[test]
    fn long_markdown_flows_on_more_pages() {
        // Anche una parola senza spazi e una riga di tabella più alta della pagina.
        let src = format!("{}\n{}\n\n|a|\n|-|\n|{}|\n", "riga\n\n".repeat(100), "x".repeat(500), "parola ".repeat(2000));
        let (pdf, _) = super::render(&src).unwrap();
        assert!(Doc::from_bytes(&pdf).unwrap().len() > 3);
        assert_eq!(Doc::from_bytes(&super::render("").unwrap().0).unwrap().len(), 1);
    }
}
