//! HTML-Mails in ein einfaches Dokumentmodell übersetzen, das egui direkt zeichnen kann.
//!
//! Bewusst keine Browser-Engine: kein JavaScript, kein CSS-Layout, nichts wird
//! nachgeladen. Übernommen wird, was die Lesbarkeit trägt – Überschriften, Hervorhebungen,
//! Farben, Links, Listen, Zitate, einfache Tabellen und Bilder. Layout-Tabellen von
//! Newslettern werden untereinander dargestellt.

use ego_tree::NodeRef;
use scraper::{Html, Node};
use std::sync::Arc;

/// Obergrenzen gegen pathologische Mails
const MAX_INPUT: usize = 4 << 20;
const MAX_BLOCKS: usize = 6000;
const MAX_DEPTH: usize = 200;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub mono: bool,
    /// Faktor relativ zur Grundschrift
    pub size: f32,
    pub color: Option<[u8; 3]>,
    pub link: Option<Arc<str>>,
}

impl Default for Style {
    fn default() -> Self {
        Style { bold: false, italic: false, underline: false, strike: false, mono: false, size: 1.0, color: None, link: None }
    }
}

#[derive(Clone, Debug)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Kind {
    Para,
    Heading(u8),
    Pre,
    /// Listeneintrag mit fertigem Aufzählungszeichen ("•", "3.")
    Item(String),
}

/// Umgebung eines Blocks
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Ctx {
    pub quote: u8,
    pub indent: u8,
    pub align: Align,
}

#[derive(Clone, Debug)]
pub enum ImgSrc {
    /// Verweis auf einen MIME-Teil (Content-ID, ohne spitze Klammern, klein geschrieben)
    Cid(String),
    Data(Arc<Vec<u8>>),
    Remote(String),
}

#[derive(Clone, Debug)]
pub enum Block {
    Text { spans: Vec<Span>, kind: Kind, ctx: Ctx },
    Image { src: ImgSrc, width: Option<f32>, height: Option<f32>, alt: String, link: Option<Arc<str>>, ctx: Ctx },
    /// Zeile einer einfachen (Daten-)Tabelle
    Row { cells: Vec<Vec<Span>>, header: bool, ctx: Ctx },
    Rule { ctx: Ctx },
}

#[derive(Clone, Debug, Default)]
pub struct Doc {
    pub blocks: Vec<Block>,
    /// Anzahl blockierbarer externer Bilder
    pub remote_images: usize,
}

impl Doc {
    pub fn parse(html: &str) -> Doc {
        let html = if html.len() > MAX_INPUT {
            let mut cut = MAX_INPUT;
            while !html.is_char_boundary(cut) {
                cut -= 1;
            }
            &html[..cut]
        } else {
            html
        };
        let dom = Html::parse_document(html);
        let mut b = Builder::default();
        b.walk_children(*dom.root_element(), &Style::default(), 0);
        b.flush();
        Doc { blocks: b.blocks, remote_images: b.remote }
    }

    /// Alle per `cid:` referenzierten Content-IDs
    pub fn cids(&self) -> Vec<&str> {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Image { src: ImgSrc::Cid(c), .. } => Some(c.as_str()),
                _ => None,
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    spans: Vec<Span>,
    kind: Option<Kind>,
    space_pending: bool,
    line_start: bool,
    pre: u32,
    ctx: Ctx,
    /// Zähler je offener Liste (None = ungeordnet)
    lists: Vec<Option<u32>>,
    remote: usize,
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

/// Unsichtbare Füllzeichen (Newsletter-Vorschautext, weiche Trennstriche, Richtungszeichen)
fn invisible(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{34f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        || (c.is_control() && c != '\n')
}

impl Builder {
    fn push_text(&mut self, text: &str, style: &Style) {
        if self.blocks.len() >= MAX_BLOCKS {
            return;
        }
        let mut out = String::new();
        for c in text.chars() {
            if invisible(c) {
                continue;
            }
            if self.pre > 0 {
                if c == '\r' {
                    continue;
                }
                out.push(if c == '\t' { ' ' } else { c });
                self.line_start = c == '\n';
                continue;
            }
            if is_ws(c) {
                if !self.line_start {
                    self.space_pending = true;
                }
                continue;
            }
            if self.space_pending && !self.line_start {
                // Ein Leerzeichen vor einem Stilwechsel gehört zum vorherigen Abschnitt,
                // damit z. B. Link-Unterstreichungen nicht mit einem Leerzeichen beginnen.
                let deco = |st: &Style| st.link.is_some() || st.underline || st.strike;
                match self.spans.last_mut() {
                    Some(last) if out.is_empty() && last.style != *style && deco(style) && !deco(&last.style) => last.text.push(' '),
                    _ => out.push(' '),
                }
            }
            self.space_pending = false;
            self.line_start = false;
            out.push(if c == '\u{a0}' { ' ' } else { c });
        }
        if out.is_empty() {
            return;
        }
        match self.spans.last_mut() {
            Some(last) if last.style == *style => last.text.push_str(&out),
            _ => self.spans.push(Span { text: out, style: style.clone() }),
        }
    }

    fn newline(&mut self, style: &Style) {
        match self.spans.last_mut() {
            Some(last) if last.style == *style => last.text.push('\n'),
            _ => self.spans.push(Span { text: "\n".into(), style: style.clone() }),
        }
        self.line_start = true;
        self.space_pending = false;
    }

    fn flush(&mut self) {
        let kind = self.kind.take().unwrap_or(Kind::Para);
        let mut spans = std::mem::take(&mut self.spans);
        self.line_start = true;
        self.space_pending = false;
        if spans.iter().all(|s| s.text.trim().is_empty()) {
            return;
        }
        // Leerzeilen/Leerzeichen am Rand abschneiden
        while spans.last().is_some_and(|s| s.text.trim().is_empty()) {
            spans.pop();
        }
        while spans.first().is_some_and(|s| s.text.trim().is_empty()) {
            spans.remove(0);
        }
        if let Some(l) = spans.last_mut() {
            let t = l.text.trim_end().len();
            l.text.truncate(t);
        }
        if kind != Kind::Pre {
            if let Some(f) = spans.first_mut() {
                f.text = f.text.trim_start().to_string();
            }
        }
        if self.blocks.len() < MAX_BLOCKS {
            self.blocks.push(Block::Text { spans, kind, ctx: self.ctx });
        }
    }

    fn walk_children(&mut self, node: NodeRef<'_, Node>, style: &Style, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for child in node.children() {
            match child.value() {
                Node::Text(t) => self.push_text(t, style),
                Node::Element(_) => self.element(child, style, depth + 1),
                _ => {}
            }
        }
    }

    fn element(&mut self, node: NodeRef<'_, Node>, parent: &Style, depth: usize) {
        let Node::Element(el) = node.value() else { return };
        let tag = el.name();
        if matches!(
            tag,
            "head" | "style" | "script" | "title" | "meta" | "link" | "template" | "svg" | "math" | "object" | "iframe" | "noscript" | "input" | "select" | "textarea" | "button" | "map" | "area" | "video" | "audio" | "canvas"
        ) {
            return;
        }
        let css = el.attr("style").unwrap_or("");
        if el.attr("hidden").is_some() || hidden_by_css(css) {
            return;
        }

        let mut s = parent.clone();
        match tag {
            "b" | "strong" => s.bold = true,
            "i" | "em" | "cite" | "dfn" | "var" => s.italic = true,
            "u" | "ins" => s.underline = true,
            "s" | "strike" | "del" => s.strike = true,
            "code" | "tt" | "kbd" | "samp" | "pre" => s.mono = true,
            "small" | "sub" | "sup" => s.size *= 0.85,
            "big" => s.size *= 1.15,
            "th" => s.bold = true,
            "a" => {
                if let Some(h) = el.attr("href").map(str::trim).filter(|h| !h.is_empty() && !h.starts_with('#')) {
                    s.link = Some(Arc::from(h));
                }
            }
            "font" => {
                if let Some(c) = el.attr("color").and_then(parse_color) {
                    s.color = Some(c);
                }
                if let Some(n) = el.attr("size").and_then(|v| v.trim().parse::<i32>().ok()) {
                    s.size = match n {
                        ..=1 => 0.75,
                        2 => 0.88,
                        3 => 1.0,
                        4 => 1.15,
                        5 => 1.35,
                        _ => 1.6,
                    };
                }
            }
            _ => {}
        }
        let heading = match tag {
            "h1" => Some((1, 1.6)),
            "h2" => Some((2, 1.4)),
            "h3" => Some((3, 1.22)),
            "h4" => Some((4, 1.1)),
            "h5" => Some((5, 1.0)),
            "h6" => Some((6, 0.92)),
            _ => None,
        };
        if let Some((_, f)) = heading {
            s.bold = true;
            s.size = f;
        }
        apply_css(css, &mut s);

        let align = el
            .attr("align")
            .and_then(parse_align)
            .or_else(|| css_value(css, "text-align").and_then(parse_align))
            .or(if tag == "center" { Some(Align::Center) } else { None });

        match tag {
            "br" => self.newline(&s),
            "hr" => {
                self.flush();
                self.blocks.push(Block::Rule { ctx: self.ctx });
            }
            "img" => self.image(el, &s, css),
            "table" => self.table(node, &s, depth),
            "ul" | "ol" | "dl" | "menu" => {
                self.flush();
                let start = el.attr("start").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(1);
                self.lists.push(if tag == "ol" { Some(start) } else { None });
                self.ctx.indent = self.ctx.indent.saturating_add(1);
                self.walk_children(node, &s, depth);
                self.flush();
                self.ctx.indent = self.ctx.indent.saturating_sub(1);
                self.lists.pop();
            }
            "li" => {
                self.flush();
                let depth_l = self.lists.len();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}.");
                        *n += 1;
                        m
                    }
                    _ => if depth_l <= 1 { "•" } else { "◦" }.to_string(),
                };
                self.kind = Some(Kind::Item(marker));
                self.with_align(align, |b| b.walk_children(node, &s, depth));
                self.flush();
            }
            "blockquote" => {
                self.flush();
                self.ctx.quote = self.ctx.quote.saturating_add(1);
                self.walk_children(node, &s, depth);
                self.flush();
                self.ctx.quote = self.ctx.quote.saturating_sub(1);
            }
            "pre" | "xmp" | "listing" | "plaintext" => {
                self.flush();
                self.pre += 1;
                self.kind = Some(Kind::Pre);
                self.walk_children(node, &s, depth);
                self.kind = Some(Kind::Pre);
                self.flush();
                self.pre -= 1;
            }
            _ if heading.is_some() => {
                self.flush();
                self.kind = Some(Kind::Heading(heading.map(|h| h.0).unwrap_or(1)));
                self.with_align(align, |b| b.walk_children(node, &s, depth));
                self.flush();
            }
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "aside" | "nav" | "center" | "address" | "figure" | "figcaption" | "form" | "fieldset" | "dt" | "dd" | "details" | "summary" | "tr" | "td" | "th" | "tbody" | "thead" | "tfoot" | "caption" | "body" | "html" => {
                self.flush();
                let indent = tag == "dd";
                if indent {
                    self.ctx.indent = self.ctx.indent.saturating_add(1);
                }
                self.with_align(align, |b| b.walk_children(node, &s, depth));
                self.flush();
                if indent {
                    self.ctx.indent = self.ctx.indent.saturating_sub(1);
                }
            }
            _ => self.walk_children(node, &s, depth),
        }
    }

    fn with_align(&mut self, align: Option<Align>, f: impl FnOnce(&mut Self)) {
        match align {
            Some(a) => {
                let old = self.ctx.align;
                self.ctx.align = a;
                f(self);
                self.flush();
                self.ctx.align = old;
            }
            None => f(self),
        }
    }

    fn image(&mut self, el: &scraper::node::Element, s: &Style, css: &str) {
        let src = el.attr("src").map(str::trim).unwrap_or("");
        let dim = |attr: &str, prop: &str| -> Option<f32> {
            el.attr(attr)
                .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
                .or_else(|| css_value(css, prop).and_then(|v| v.trim_end_matches("px").trim().parse::<f32>().ok()))
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        let (w, h) = (dim("width", "width"), dim("height", "height"));
        // Zählpixel und Abstandshalter
        if w.is_some_and(|w| w <= 3.0) || h.is_some_and(|h| h <= 3.0) {
            return;
        }
        let alt: String = el.attr("alt").unwrap_or("").chars().filter(|c| !invisible(*c)).collect::<String>().trim().to_string();
        let lower = src.to_ascii_lowercase();
        let source = if let Some(c) = lower.strip_prefix("cid:") {
            ImgSrc::Cid(c.trim().trim_matches(['<', '>']).to_string())
        } else if lower.starts_with("data:image/") {
            match decode_data_url(src) {
                Some(d) => ImgSrc::Data(Arc::new(d)),
                None => return,
            }
        } else if lower.starts_with("https://") || lower.starts_with("http://") {
            ImgSrc::Remote(src.to_string())
        } else {
            return;
        };
        // kleine Symbole (Emoji-Grafiken, Social-Icons) mitten im Text: Alternativtext genügt
        let tiny = w.is_some_and(|w| w <= 24.0) && h.is_some_and(|h| h <= 24.0);
        if tiny && !alt.is_empty() && matches!(source, ImgSrc::Remote(_)) {
            self.push_text(&alt, s);
            return;
        }
        if matches!(source, ImgSrc::Remote(_)) {
            self.remote += 1;
        }
        self.flush();
        if self.blocks.len() < MAX_BLOCKS {
            self.blocks.push(Block::Image { src: source, width: w, height: h, alt, link: s.link.clone(), ctx: self.ctx });
        }
    }

    fn table(&mut self, node: NodeRef<'_, Node>, s: &Style, depth: usize) {
        self.flush();
        // Wie im Quirks-Modus der Browser: Tabellen erben keine Textausrichtung.
        // (`<td align=center>` um eine Newsletter-Box zentriert die Box, nicht ihren Text;
        // `<table align=…>` positioniert nur die Tabelle.) Zellen setzen sie selbst.
        let outer = self.ctx.align;
        self.ctx.align = Align::Left;
        let rows = table_rows(node);
        let max_cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        let nested = node.descendants().skip(1).any(|d| matches!(d.value(), Node::Element(e) if e.name() == "table"));
        let inline_only = rows.iter().flatten().all(|c| {
            !c.descendants().any(|d| {
                matches!(d.value(), Node::Element(e) if matches!(e.name(), "img" | "table" | "ul" | "ol" | "blockquote" | "pre" | "hr" | "h1" | "h2" | "h3"))
            })
        });
        if !nested && inline_only && (2..=8).contains(&max_cols) {
            for row in &rows {
                let header = row.iter().all(|c| matches!(c.value(), Node::Element(e) if e.name() == "th"));
                let cells: Vec<Vec<Span>> = row
                    .iter()
                    .map(|c| {
                        let mut sub = Builder { ctx: Ctx::default(), line_start: true, ..Default::default() };
                        let mut cs = s.clone();
                        if header {
                            cs.bold = true;
                        }
                        if let Node::Element(e) = c.value() {
                            apply_css(e.attr("style").unwrap_or(""), &mut cs);
                        }
                        sub.walk_children(*c, &cs, depth);
                        sub.flush();
                        let mut out: Vec<Span> = vec![];
                        for b in sub.blocks {
                            if let Block::Text { spans, .. } = b {
                                if !out.is_empty() {
                                    out.push(Span { text: "\n".into(), style: cs.clone() });
                                }
                                out.extend(spans);
                            }
                        }
                        out
                    })
                    .collect();
                if cells.iter().any(|c| !c.is_empty()) && self.blocks.len() < MAX_BLOCKS {
                    self.blocks.push(Block::Row { cells, header, ctx: self.ctx });
                }
            }
        } else {
            // Layout-Tabelle: Zellen untereinander (jede Zelle wertet ihr align selbst aus)
            for row in &rows {
                for cell in row {
                    self.element(*cell, s, depth + 1);
                }
            }
        }
        self.flush();
        self.ctx.align = outer;
    }
}

/// Zeilen (Listen von Zellen) einer Tabelle, ohne in verschachtelte Tabellen abzusteigen
fn table_rows(table: NodeRef<'_, Node>) -> Vec<Vec<NodeRef<'_, Node>>> {
    fn rows_of<'a>(n: NodeRef<'a, Node>, out: &mut Vec<Vec<NodeRef<'a, Node>>>) {
        for c in n.children() {
            if let Node::Element(e) = c.value() {
                match e.name() {
                    "tr" => out.push(c.children().filter(|x| matches!(x.value(), Node::Element(e) if matches!(e.name(), "td" | "th"))).collect()),
                    "tbody" | "thead" | "tfoot" => rows_of(c, out),
                    _ => {}
                }
            }
        }
    }
    let mut out = vec![];
    rows_of(table, &mut out);
    out
}

fn hidden_by_css(css: &str) -> bool {
    if css.is_empty() {
        return false;
    }
    let v = |k: &str| css_value(css, k).map(|v| v.to_ascii_lowercase());
    v("display").is_some_and(|d| d.starts_with("none"))
        || v("visibility").is_some_and(|d| d.starts_with("hidden"))
        || v("mso-hide").is_some_and(|d| d.starts_with("all"))
        || v("max-height").is_some_and(|d| is_zero(&d))
        || v("font-size").is_some_and(|d| is_zero(&d))
        || v("opacity").is_some_and(|d| is_zero(&d))
}

fn is_zero(v: &str) -> bool {
    let n = v.trim_end_matches("!important").trim().trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
    n.parse::<f32>().is_ok_and(|x| x == 0.0)
}

/// Wert einer CSS-Eigenschaft aus einem style-Attribut (letzter gewinnt)
fn css_value<'a>(css: &'a str, key: &str) -> Option<&'a str> {
    let mut found = None;
    for decl in css.split(';') {
        if let Some((k, v)) = decl.split_once(':') {
            if k.trim().eq_ignore_ascii_case(key) {
                found = Some(v.trim().trim_end_matches("!important").trim());
            }
        }
    }
    found
}

fn apply_css(css: &str, s: &mut Style) {
    if css.is_empty() {
        return;
    }
    if let Some(c) = css_value(css, "color").and_then(parse_color) {
        s.color = Some(c);
    }
    if let Some(w) = css_value(css, "font-weight") {
        let w = w.to_ascii_lowercase();
        s.bold = match w.as_str() {
            "bold" | "bolder" => true,
            "normal" | "lighter" => false,
            n => n.parse::<u32>().map(|n| n >= 600).unwrap_or(s.bold),
        };
    }
    if let Some(st) = css_value(css, "font-style") {
        s.italic = st.eq_ignore_ascii_case("italic") || st.eq_ignore_ascii_case("oblique");
    }
    if let Some(d) = css_value(css, "text-decoration").or_else(|| css_value(css, "text-decoration-line")) {
        let d = d.to_ascii_lowercase();
        s.underline = d.contains("underline");
        s.strike = d.contains("line-through");
    }
    if let Some(f) = css_value(css, "font-family") {
        let f = f.to_ascii_lowercase();
        if f.contains("mono") || f.contains("courier") || f.contains("consolas") {
            s.mono = true;
        }
    }
    if let Some(sz) = css_value(css, "font-size").and_then(|v| font_size(v, s.size)) {
        s.size = sz;
    }
}

/// Schriftgröße als Faktor zur Grundschrift (≈ 14,5 px)
fn font_size(v: &str, current: f32) -> Option<f32> {
    let v = v.trim().to_ascii_lowercase();
    let num = |suffix: &str| v.strip_suffix(suffix).and_then(|n| n.trim().parse::<f32>().ok());
    let f = if let Some(px) = num("px") {
        px / 14.5
    } else if let Some(pt) = num("pt") {
        pt * 1.333 / 14.5
    } else if let Some(em) = num("rem").or_else(|| num("em")) {
        em * if v.ends_with("rem") { 1.0 } else { current }
    } else if let Some(p) = num("%") {
        p / 100.0 * current
    } else {
        match v.as_str() {
            "xx-small" => 0.65,
            "x-small" => 0.75,
            "small" | "smaller" => 0.88,
            "medium" => 1.0,
            "large" | "larger" => 1.15,
            "x-large" => 1.4,
            "xx-large" => 1.7,
            _ => return None,
        }
    };
    f.is_finite().then(|| f.clamp(0.75, 2.2))
}

fn parse_align(v: &str) -> Option<Align> {
    match v.trim().to_ascii_lowercase().as_str() {
        "center" | "middle" => Some(Align::Center),
        "right" | "end" => Some(Align::Right),
        "left" | "start" | "justify" => Some(Align::Left),
        _ => None,
    }
}

pub fn parse_color(v: &str) -> Option<[u8; 3]> {
    let v = v.trim().to_ascii_lowercase();
    if let Some(h) = v.strip_prefix('#') {
        let h: String = h.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        let p = |s: &str| u8::from_str_radix(s, 16).ok();
        return match h.len() {
            3 | 4 => {
                let c: Vec<u8> = h.chars().take(3).filter_map(|c| p(&format!("{c}{c}"))).collect();
                (c.len() == 3).then(|| [c[0], c[1], c[2]])
            }
            6 | 8 => Some([p(&h[0..2])?, p(&h[2..4])?, p(&h[4..6])?]),
            _ => None,
        };
    }
    if let Some(args) = v.strip_prefix("rgba(").or_else(|| v.strip_prefix("rgb(")) {
        let parts: Vec<f32> = args
            .trim_end_matches(')')
            .split([',', ' ', '/'])
            .filter(|p| !p.is_empty())
            .take(3)
            .filter_map(|p| match p.strip_suffix('%') {
                Some(n) => n.parse::<f32>().ok().map(|n| n * 2.55),
                None => p.parse::<f32>().ok(),
            })
            .collect();
        return (parts.len() == 3).then(|| [parts[0].clamp(0.0, 255.0) as u8, parts[1].clamp(0.0, 255.0) as u8, parts[2].clamp(0.0, 255.0) as u8]);
    }
    Some(match v.as_str() {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [255, 0, 0],
        "darkred" | "maroon" => [128, 0, 0],
        "green" => [0, 128, 0],
        "darkgreen" => [0, 100, 0],
        "lime" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "navy" | "darkblue" => [0, 0, 128],
        "gray" | "grey" => [128, 128, 128],
        "darkgray" | "darkgrey" => [169, 169, 169],
        "silver" | "lightgray" | "lightgrey" => [192, 192, 192],
        "dimgray" | "dimgrey" => [105, 105, 105],
        "purple" => [128, 0, 128],
        "orange" => [255, 165, 0],
        "teal" => [0, 128, 128],
        "olive" => [128, 128, 0],
        "yellow" => [255, 255, 0],
        "fuchsia" | "magenta" => [255, 0, 255],
        "aqua" | "cyan" => [0, 255, 255],
        "brown" => [165, 42, 42],
        _ => return None,
    })
}

pub fn decode_data_url(src: &str) -> Option<Vec<u8>> {
    let (meta, data) = src.split_once(',')?;
    if !meta.to_ascii_lowercase().ends_with(";base64") || data.len() > 8 << 20 {
        return None;
    }
    base64_decode(data)
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(d: &Doc) -> Vec<String> {
        d.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text { spans, .. } => Some(spans.iter().map(|s| s.text.as_str()).collect()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn basics() {
        let d = Doc::parse("<html><head><style>p{}</style><title>x</title></head><body><h1>Titel</h1><p>Hallo <b>fette</b>   <a href='https://x.de'>Welt</a>&nbsp;!</p><p style='display:none'>versteckt</p></body></html>");
        assert_eq!(texts(&d), vec!["Titel", "Hallo fette Welt !"]);
        let Block::Text { spans, .. } = &d.blocks[1] else { panic!() };
        assert!(spans.iter().any(|s| s.style.bold && s.text.trim() == "fette"));
        // Leerzeichen gehören nicht in den unterstrichenen Link
        assert!(spans.iter().any(|s| s.style.link.is_some() && s.text == "Welt"));
        assert!(spans.iter().any(|s| s.style.link.as_deref() == Some("https://x.de")));
        assert!(matches!(&d.blocks[0], Block::Text { kind: Kind::Heading(1), .. }));
    }

    #[test]
    fn lists_quotes_br() {
        let d = Doc::parse("<ol><li>eins</li><li>zwei<br>Zeile</li></ol><blockquote>zitat</blockquote>");
        let kinds: Vec<_> = d.blocks.iter().filter_map(|b| if let Block::Text { kind, ctx, .. } = b { Some((kind.clone(), ctx.quote)) } else { None }).collect();
        assert_eq!(kinds[0].0, Kind::Item("1.".into()));
        assert_eq!(kinds[1].0, Kind::Item("2.".into()));
        assert_eq!(kinds[2].1, 1);
        assert_eq!(texts(&d)[1], "zwei\nZeile");
    }

    #[test]
    fn tables_and_images() {
        let d = Doc::parse(
            "<table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>\
             <table><tr><td><table><tr><td>innen</td></tr></table></td></tr></table>\
             <img src='cid:Bild1@x' width=200><img src='https://t.example/p.gif' width=1 height=1><img src='https://x/y.png'>",
        );
        let rows = d.blocks.iter().filter(|b| matches!(b, Block::Row { .. })).count();
        assert_eq!(rows, 2);
        assert!(texts(&d).contains(&"innen".to_string()));
        assert_eq!(d.cids(), vec!["bild1@x"]);
        assert_eq!(d.remote_images, 1); // Zählpixel nicht mitgezählt
    }

    #[test]
    fn table_resets_alignment() {
        let d = Doc::parse("<table><tr><td align=center><table width=600><tr><td>links<p align=center>mitte</p></td></tr></table></td></tr></table>");
        let aligns: Vec<_> = d.blocks.iter().filter_map(|b| if let Block::Text { ctx, .. } = b { Some(ctx.align) } else { None }).collect();
        assert_eq!(aligns, vec![Align::Left, Align::Center]);
        let d = Doc::parse("<div align=center><table><tr><td>a</td><td>b</td></tr></table><p>danach</p></div>");
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Row { ctx, .. } if ctx.align == Align::Left)));
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Text { ctx, .. } if ctx.align == Align::Center)));
    }

    #[test]
    fn colors_and_sizes() {
        assert_eq!(parse_color("#abc"), Some([0xaa, 0xbb, 0xcc]));
        assert_eq!(parse_color("rgb(10, 20, 30)"), Some([10, 20, 30]));
        assert_eq!(parse_color("Navy"), Some([0, 0, 128]));
        assert_eq!(parse_color("nonsense"), None);
        assert_eq!(font_size("29px", 1.0), Some(2.0));
        assert_eq!(font_size("200%", 1.0), Some(2.0));
        assert_eq!(base64_decode("SGFsbG8=").unwrap(), b"Hallo");
    }

    #[test]
    fn garbage_does_not_panic() {
        let _ = Doc::parse("<<<table><tr><td><li><b><a href=>x</table></ol><img src=data:image/png;base64,!!!>");
        let deep = "<div>".repeat(5000) + "tief" + &"</div>".repeat(5000);
        let _ = Doc::parse(&deep);
    }
}
