//! Bounded, inert typography for the click-through preview. The tokenizer
//! never constructs a DOM. Attributes, styles, links and resource locations
//! are ignored. Only text already present in the public plain representation
//! may be shown, in exactly the same character order.
use super::*;
use html5ever::tokenizer::{
    BufferQueue, CharacterTokens, StartTag, TagToken, Token, TokenSink, TokenSinkResult, Tokenizer,
};
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;

pub struct Content {
    plain: String,
    blocks: Vec<Block>,
}

impl std::fmt::Debug for Content {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("PreviewContent") }
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Style { #[default] Normal, Heading, List, Quote, Code }
enum Block { Text(Style, String), Row(Vec<String>, bool) }

#[derive(Default)]
struct Layout {
    blocks: Vec<Block>,
    style: Style,
    text: String,
    skip: Option<String>,
    row: Option<Vec<String>>,
    cell: bool,
    header: bool,
    failed: bool,
}

impl Layout {
    fn line(&mut self) {
        if self.cell {
            self.text.push(' ');
            return;
        }
        let text = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        self.text.clear();
        if !text.is_empty() { self.blocks.push(Block::Text(self.style, text)); }
    }

    fn finish_cell(&mut self) {
        if !self.cell { return; }
        self.cell = false;
        if let Some(row) = self.row.as_mut() {
            if row.len() >= 32 { self.failed = true; return; }
            row.push(self.text.split_whitespace().collect::<Vec<_>>().join(" "));
            self.text.clear();
        }
    }

    fn finish_row(&mut self) {
        self.finish_cell();
        if let Some(row) = self.row.take().filter(|r| !r.is_empty()) {
            self.blocks.push(Block::Row(row, self.header));
        }
        self.header = false;
    }

    fn tag(&mut self, name: &str, open: bool) {
        if let Some(skip) = &self.skip {
            if !open && name == skip { self.skip = None; }
            return;
        }
        match name {
            "head" | "script" | "style" | "title" | "iframe" | "object" | "template" |
            "math" | "svg" | "noscript" | "textarea" if open => self.skip = Some(name.to_owned()),
            "tr" => {
                self.finish_row();
                self.line();
                if open { self.row = Some(Vec::new()); }
            }
            "td" | "th" => {
                self.finish_cell();
                if open {
                    self.header |= name == "th";
                    self.cell = self.row.is_some();
                    if !self.cell { self.failed = true; }
                }
            }
            "table" if self.cell => self.failed = true,
            "table" => { self.finish_row(); self.line(); }
            "br" | "p" | "div" | "hr" => self.line(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "blockquote" | "pre" => {
                self.line();
                if !self.cell {
                    self.style = if !open { Style::Normal } else { match name {
                        "li" => Style::List, "blockquote" => Style::Quote,
                        "pre" => Style::Code, _ => Style::Heading,
                    }};
                }
            }
            _ => {}
        }
    }

    fn parse(html: &str, plain: &str) -> Option<Vec<Block>> {
        if plain.trim().is_empty() || plain.contains('\0') || html.contains('\0') { return None; }
        let mut input = BufferQueue::default();
        input.push_back(html.into());
        let mut parser = Tokenizer::new(Self::default(), Default::default());
        let _ = parser.feed(&mut input);
        parser.end();
        let mut layout = parser.sink;
        layout.finish_row();
        layout.line();
        if layout.failed || layout.skip.is_some() || layout.blocks.len() > 256 { return None; }
        let mut visible = String::new();
        let mut formatted = false;
        for block in &layout.blocks {
            match block {
                Block::Text(style, text) => {
                    formatted |= *style != Style::Normal;
                    visible.push_str(text);
                }
                Block::Row(cells, _) => {
                    formatted = true;
                    for cell in cells { visible.push_str(cell); }
                }
            }
        }
        let visible = visible.chars().filter(|c| !c.is_whitespace());
        (formatted && visible.eq(plain.chars().filter(|c| !c.is_whitespace()))).then_some(layout.blocks)
    }
}

impl TokenSink for Layout {
    type Handle = ();
    fn process_token(&mut self, token: Token, _: u64) -> TokenSinkResult<()> {
        if self.blocks.len() > 256 { self.failed = true; }
        if !self.failed {
            match token {
                TagToken(t) => self.tag(t.name.as_ref(), t.kind == StartTag),
                CharacterTokens(chars) if self.skip.is_none() => self.text.push_str(&chars),
                _ => {}
            }
        }
        TokenSinkResult::Continue
    }
}

impl Content {
    pub fn read(core: &tiez_core::Core, id: i64, rich: bool) -> tiez_core::error::AppResult<Arc<Self>> {
        let layout = rich && core.db.settings_repo.get("app.rich_text_snapshot_preview")?.as_deref() == Some("true");
        let (plain, html) = core.preview_parts(id, layout)?;
        let blocks = html.and_then(|s| Layout::parse(&s, &plain)).unwrap_or_default();
        Ok(Arc::new(Self { plain, blocks }))
    }

    pub(super) fn formatted(&self) -> bool { !self.blocks.is_empty() }

    pub(super) fn view(&self, cx: &Context<PreviewModel>) -> gpui::AnyElement {
        if !self.formatted() { return div().child(SharedString::from(self.plain.clone())).into_any_element(); }
        let theme = cx.theme();
        let columns = self.blocks.iter().filter_map(|block| match block {
            Block::Row(row, _) => Some(row.len()), _ => None,
        }).max().unwrap_or(1).clamp(1, 5);
        let mut body = v_flex().w_full();
        for (index, block) in self.blocks.iter().take(16).enumerate() {
            match block {
                Block::Text(style, text) => {
                    let text = if *style == Style::List { format!("•  {text}") } else { text.clone() };
                    body = body.child(div().py_0p5().w_full()
                        .when(*style == Style::Heading, |v| v.text_size(px(15.)).font_weight(gpui::FontWeight::SEMIBOLD))
                        .when(*style == Style::Quote, |v| v.pl_2().border_l_2().border_color(theme.accent).text_color(theme.muted_foreground))
                        .when(*style == Style::Code, |v| v.p_1().rounded_sm().bg(theme.secondary).font_family("Consolas"))
                        .child(SharedString::from(text)));
                }
                Block::Row(row, header) => {
                    let mut line = h_flex().w_full().h(px(23.)).overflow_hidden()
                        .border_b_1().border_color(theme.border)
                        .when(*header, |v| v.font_weight(gpui::FontWeight::SEMIBOLD).bg(theme.secondary))
                        .when(!*header && index % 2 == 0, |v| v.bg(theme.secondary.opacity(0.35)));
                    for col in 0..columns {
                        let value = row.get(col).cloned().unwrap_or_default();
                        let value = if col + 1 == columns && row.len() > columns { format!("{value} …") } else { value };
                        line = line.child(div().w(relative(1. / columns as f32)).truncate()
                            .border_r_1().border_color(theme.border).px_1().child(SharedString::from(value)));
                    }
                    body = body.child(line);
                }
            }
        }
        body.into_any_element()
    }
}
