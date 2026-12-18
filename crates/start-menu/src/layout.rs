//! Where everything goes, in device-independent pixels: Windows XP's arrangement (pinned and
//! frequently used programs on the left, "All programs" at their foot, places on the right,
//! sign out and power at the bottom) with Windows 11's search box on top. Searching replaces
//! the left column with results, as Windows Vista did; the right column stays. All programs
//! replaces it with a scrolling list, folders opening in place, as Windows 7 did.

use wm_engine::user_search::Found;

use crate::model::{Entry, Place, TreeItem, TreeKind};
use crate::store::Pin;

pub const WIDTH: f32 = 540.0;
pub const HEIGHT: f32 = 640.0;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Rect {
    pub const fn new(l: f32, t: f32, r: f32, b: f32) -> Self {
        Self { l, t, r, b }
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
    pub fn width(&self) -> f32 {
        self.r - self.l
    }
    pub fn height(&self) -> f32 {
        self.b - self.t
    }
    pub fn overlaps(&self, o: &Self) -> bool {
        self.l < o.r && o.l < self.r && self.t < o.b && o.t < self.b
    }
}

pub const SEARCH_BOX: Rect = Rect::new(20.0, 18.0, WIDTH - 20.0, 54.0);
const BODY_TOP: f32 = 70.0;
pub const FOOTER: Rect = Rect::new(0.0, HEIGHT - 60.0, WIDTH, HEIGHT);
const BODY_BOTTOM: f32 = HEIGHT - 66.0;
pub const LEFT: Rect = Rect::new(10.0, BODY_TOP, 306.0, BODY_BOTTOM);
pub const PANEL: Rect = Rect::new(312.0, BODY_TOP, WIDTH - 10.0, BODY_BOTTOM);
pub const USER: Rect = Rect::new(18.0, HEIGHT - 50.0, 300.0, HEIGHT - 10.0);

/// What a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Launch { target: String, name: String, pinned: bool, frequent: bool },
    File { path: String, folder: bool },
    Place(Place),
    AllPrograms,
    /// Opens or closes a folder of the All programs list (`key` from [`TreeKind::Folder`]).
    Folder { key: String },
    /// Leaves All programs.
    Back,
    SignOut,
    Power,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Pinned,
    Frequent,
    Place { strong: bool },
    AllPrograms,
    Back,
    Folder,
    Program,
    File,
    Footer,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub rect: Rect,
    pub act: Act,
    pub title: String,
    pub subtitle: Option<String>,
    /// Target whose shell icon is shown.
    pub icon: Option<String>,
    pub icon_size: f32,
    /// A Segoe Fluent Icons glyph instead of an icon.
    pub glyph: Option<char>,
    pub style: Style,
    /// Opens a submenu.
    pub chevron: bool,
    /// A folder of the All programs list: open (chevron down) or closed (chevron right).
    pub expand: Option<bool>,
    /// Moves the icon and text right (folder depth).
    pub indent: f32,
    /// In the scrolling list: `rect` is where it is now, and only the part inside the list's
    /// view shows.
    pub scrolls: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Deco {
    Separator(Rect),
    Header { text: String, rect: Rect },
    Note { text: String, rect: Rect },
}

/// The state the layout depends on.
#[derive(Debug, Clone, Default)]
pub struct Input<'a> {
    pub pins: &'a [Pin],
    pub frequent: &'a [Entry],
    pub places: &'a [Place],
    pub query: &'a str,
    pub programs: &'a [Entry],
    pub files: &'a [Found],
    pub file_note: Option<&'a str>,
    pub searching: bool,
    pub loading: bool,
    /// All programs is shown instead of the pinned and frequent programs.
    pub all_programs: Option<&'a [TreeItem]>,
    /// How far the list is scrolled, in DIPs (clamped by [`layout`]).
    pub scroll: f32,
}

/// The part of the left column that scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Scroll {
    /// Where the list shows.
    pub view: Rect,
    /// Height of everything in it.
    pub content: f32,
    pub offset: f32,
}

/// Width of the strip at the list's right edge that holds the scroll bar.
pub const SCROLLBAR: f32 = 10.0;

impl Scroll {
    pub fn max_offset(&self) -> f32 {
        (self.content - self.view.height()).max(0.0)
    }
    /// The scroll bar's thumb, when there is anything to scroll.
    pub fn thumb(&self) -> Option<Rect> {
        let h = self.view.height();
        if self.content <= h + 0.5 {
            return None;
        }
        let len = (h * h / self.content).max(28.0).min(h);
        let top = self.view.t + (h - len) * (self.offset / self.max_offset()).clamp(0.0, 1.0);
        Some(Rect::new(self.view.r - SCROLLBAR, top, self.view.r, top + len))
    }
    /// The scroll bar's strip, when there is a thumb.
    pub fn bar(&self) -> Option<Rect> {
        self.thumb().map(|_| Rect::new(self.view.r - SCROLLBAR, self.view.t, self.view.r, self.view.b))
    }
    /// The offset that puts the thumb's top at `thumb_top` (dragging).
    pub fn offset_for_thumb(&self, thumb_top: f32) -> f32 {
        let Some(t) = self.thumb() else { return 0.0 };
        let travel = self.view.height() - t.height();
        if travel <= 0.0 { 0.0 } else { ((thumb_top - self.view.t) / travel * self.max_offset()).clamp(0.0, self.max_offset()) }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Layout {
    pub rows: Vec<Row>,
    pub decos: Vec<Deco>,
    /// Headers and notes that scroll with the list.
    pub list_decos: Vec<Deco>,
    pub scroll: Option<Scroll>,
}

impl Layout {
    /// Whether any of row `i` shows.
    pub fn visible(&self, i: usize) -> bool {
        let r = &self.rows[i];
        match (&self.scroll, r.scrolls) {
            (Some(s), true) => r.rect.b > s.view.t && r.rect.t < s.view.b,
            _ => true,
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        if let Some(bar) = self.scroll.and_then(|s| s.bar())
            && bar.contains(x, y)
        {
            return None;
        }
        self.rows.iter().enumerate().position(|(i, r)| {
            r.rect.contains(x, y) && (!r.scrolls || self.scroll.is_none_or(|s| s.view.contains(x, y))) && self.visible(i)
        })
    }

    /// The offset that brings row `i` wholly into view, if it scrolls and is not.
    pub fn offset_to_show(&self, i: usize) -> Option<f32> {
        let s = self.scroll?;
        let r = self.rows.get(i).filter(|r| r.scrolls)?.rect;
        if r.t < s.view.t {
            Some((s.offset - (s.view.t - r.t)).max(0.0))
        } else if r.b > s.view.b {
            Some((s.offset + (r.b - s.view.b)).min(s.max_offset()))
        } else {
            None
        }
    }
}

/// Icon for places whose own target has none the shell can draw.
pub const RECENT_ICON: &str = "shell:Recent";
pub const RUN_ICON: &str = "shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}";

fn place_row(p: &Place, rect: Rect, strong: bool) -> Option<Row> {
    let (title, icon, chevron) = match p {
        Place::Open { label, target } => {
            let icon = if target.starts_with("ms-settings:") { crate::model::SETTINGS.to_owned() } else { target.clone() };
            (label.clone(), icon, false)
        }
        Place::Recent => ("Recent items".to_owned(), RECENT_ICON.to_owned(), true),
        Place::Run => ("Run…".to_owned(), RUN_ICON.to_owned(), false),
        Place::Separator => return None,
    };
    Some(Row {
        rect,
        act: Act::Place(p.clone()),
        title,
        subtitle: None,
        icon: Some(icon),
        icon_size: 20.0,
        glyph: None,
        style: Style::Place { strong },
        chevron,
        expand: None,
        indent: 0.0,
        scrolls: false,
    })
}

fn launch_row(e: &Entry, rect: Rect, style: Style, pinned: bool, frequent: bool, icon_size: f32) -> Row {
    Row {
        rect,
        act: Act::Launch { target: e.target.clone(), name: e.name.clone(), pinned, frequent },
        title: e.name.clone(),
        subtitle: None,
        icon: Some(e.target.clone()),
        icon_size,
        glyph: None,
        style,
        chevron: false,
        expand: None,
        indent: 0.0,
        scrolls: false,
    }
}

fn split_path(path: &str) -> (String, String) {
    let trimmed = path.trim_end_matches('\\');
    match trimmed.rfind('\\') {
        Some(i) if i + 1 < trimmed.len() => (trimmed[i + 1..].to_owned(), trimmed[..i.max(2)].to_owned()),
        _ => (trimmed.to_owned(), String::new()),
    }
}

/// Places list rows by their position in the list (`y` from its top); [`finish_list`] then
/// moves them by the scroll offset, once the list's length is known.
struct List {
    view: Rect,
    offset: f32,
    y: f32,
}

impl List {
    fn rect(&self, h: f32) -> Rect {
        let t = self.view.t + self.y;
        Rect::new(self.view.l, t, self.view.r - SCROLLBAR, t + h)
    }
}

/// Row height in the All programs list and in search results for programs.
pub const LIST_ROW: f32 = 36.0;

pub fn layout(i: &Input) -> Layout {
    let mut out = Layout::default();
    let (l, r) = (LEFT.l, LEFT.r);
    let all_top = LEFT.b - 42.0;
    let foot_row = |act: Act, title: &str, style: Style| Row {
        rect: Rect::new(l, all_top, r, LEFT.b - 2.0),
        act,
        title: title.into(),
        subtitle: None,
        icon: None,
        icon_size: 0.0,
        glyph: None,
        style,
        chevron: style == Style::AllPrograms,
        expand: None,
        indent: 0.0,
        scrolls: false,
    };
    if !i.query.trim().is_empty() {
        // Left: search results, every one of them, scrolling.
        let mut list = List { view: LEFT, offset: i.scroll.max(0.0), y: 0.0 };
        if !i.programs.is_empty() {
            out.list_decos.push(Deco::Header { text: "Programs".into(), rect: Rect { l: l + 12.0, ..list.rect(24.0) } });
            list.y += 24.0;
            for e in i.programs {
                let mut row = launch_row(e, list.rect(LIST_ROW), Style::Program, false, false, 24.0);
                row.scrolls = true;
                out.rows.push(row);
                list.y += LIST_ROW;
            }
            list.y += 6.0;
        }
        if !i.files.is_empty() {
            out.list_decos.push(Deco::Header { text: "Files and folders".into(), rect: Rect { l: l + 12.0, ..list.rect(24.0) } });
            list.y += 24.0;
            for f in i.files {
                let (name, folder) = split_path(&f.path);
                out.rows.push(Row {
                    rect: list.rect(44.0),
                    act: Act::File { path: f.path.clone(), folder: f.folder },
                    title: name,
                    subtitle: Some(folder),
                    icon: Some(f.path.clone()),
                    icon_size: 24.0,
                    glyph: None,
                    style: Style::File,
                    chevron: false,
                    expand: None,
                    indent: 0.0,
                    scrolls: true,
                });
                list.y += 44.0;
            }
        }
        let note = if let Some(n) = i.file_note {
            Some(n.to_owned())
        } else if i.searching && i.files.is_empty() {
            Some("Searching files…".to_owned())
        } else if i.programs.is_empty() && i.files.is_empty() {
            Some(format!("Nothing matches “{}”.", i.query.trim()))
        } else {
            None
        };
        if let Some(text) = note {
            // Room for three lines.
            list.y += 8.0;
            let rect = list.rect(56.0);
            out.list_decos.push(Deco::Note { text, rect: Rect::new(l + 12.0, rect.t, r - 8.0, rect.b) });
            list.y += 56.0;
        }
        finish_list(&mut out, list);
    } else if let Some(tree) = i.all_programs {
        // Left: All programs, scrolling above a Back button where All programs was.
        let view = Rect::new(l, LEFT.t, r, all_top - 9.0);
        let mut list = List { view, offset: i.scroll.max(0.0), y: 0.0 };
        for t in tree {
            let (act, icon, style, expand) = match &t.kind {
                TreeKind::Folder { key, open } => (Act::Folder { key: key.clone() }, FOLDER_ICON.to_owned(), Style::Folder, Some(*open)),
                TreeKind::Program { target } => (
                    Act::Launch { target: target.clone(), name: t.name.clone(), pinned: false, frequent: false },
                    target.clone(),
                    Style::Program,
                    None,
                ),
            };
            out.rows.push(Row {
                rect: list.rect(LIST_ROW),
                act,
                title: t.name.clone(),
                subtitle: None,
                icon: Some(icon),
                icon_size: 24.0,
                glyph: None,
                style,
                chevron: false,
                expand,
                indent: 18.0 * t.depth.min(6) as f32,
                scrolls: true,
            });
            list.y += LIST_ROW;
        }
        if tree.is_empty() {
            let rect = list.rect(32.0);
            out.list_decos.push(Deco::Note { text: if i.loading { "Loading programs…" } else { "No programs found." }.into(), rect: Rect::new(l + 12.0, rect.t, r - 8.0, rect.b) });
            list.y += 32.0;
        }
        finish_list(&mut out, list);
        out.decos.push(Deco::Separator(Rect::new(l + 8.0, all_top - 5.0, r - 8.0, all_top - 4.0)));
        let mut back = foot_row(Act::Back, "Back", Style::Back);
        back.glyph = Some('\u{E76B}');
        back.icon_size = 16.0;
        out.rows.push(back);
    } else {
        // Left: pinned, separator, frequently used … All programs.
        let mut y = LEFT.t + 4.0;
        for p in i.pins {
            if y + 44.0 > LEFT.b - 100.0 {
                break;
            }
            let e = Entry { name: p.name.clone(), target: p.target.clone() };
            out.rows.push(launch_row(&e, Rect::new(l, y, r, y + 44.0), Style::Pinned, true, false, 32.0));
            y += 44.0;
        }
        if !i.pins.is_empty() {
            out.decos.push(Deco::Separator(Rect::new(l + 8.0, y + 4.0, r - 8.0, y + 5.0)));
            y += 9.0;
        }
        for e in i.frequent {
            if y + 40.0 > all_top - 9.0 {
                break;
            }
            out.rows.push(launch_row(e, Rect::new(l, y, r, y + 40.0), Style::Frequent, false, true, 24.0));
            y += 40.0;
        }
        if i.frequent.is_empty() && i.loading {
            out.decos.push(Deco::Note { text: "Loading programs…".into(), rect: Rect::new(l + 12.0, y, r - 8.0, y + 32.0) });
        }
        out.decos.push(Deco::Separator(Rect::new(l + 8.0, all_top - 5.0, r - 8.0, all_top - 4.0)));
        out.rows.push(foot_row(Act::AllPrograms, "All programs", Style::AllPrograms));
    }

    // Right: places, as on Windows XP; the first group in bold.
    let mut y = PANEL.t + 6.0;
    let mut strong = true;
    for p in i.places {
        if *p == Place::Separator {
            out.decos.push(Deco::Separator(Rect::new(PANEL.l + 12.0, y + 4.0, PANEL.r - 12.0, y + 5.0)));
            y += 9.0;
            strong = false;
            continue;
        }
        if y + 32.0 > PANEL.b - 4.0 {
            break;
        }
        if let Some(row) = place_row(p, Rect::new(PANEL.l + 4.0, y, PANEL.r - 4.0, y + 32.0), strong) {
            out.rows.push(row);
        }
        y += 32.0;
    }

    // Footer: Sign out and Power, at the right as Windows XP's Log Off and Turn Off.
    let footer_button = |l: f32, r: f32, title: &str, glyph: char, act: Act| Row {
        rect: Rect::new(l, FOOTER.t + 12.0, r, FOOTER.b - 12.0),
        act,
        title: title.into(),
        subtitle: None,
        icon: None,
        icon_size: 16.0,
        glyph: Some(glyph),
        style: Style::Footer,
        chevron: false,
        expand: None,
        indent: 0.0,
        scrolls: false,
    };
    out.rows.push(footer_button(WIDTH - 236.0, WIDTH - 124.0, "Sign out", '\u{E77B}', Act::SignOut));
    out.rows.push(footer_button(WIDTH - 118.0, WIDTH - 16.0, "Power", '\u{E7E8}', Act::Power));
    out
}

/// The folder whose Windows context menu a right-click on this row shows, as a path or a shell
/// name (`shell:::{…}`): folders in search results, folder places, and All programs' folders
/// (found below `roots`, the Start menu folders, yours first). Other rows get the menu's own.
pub fn shell_folder(act: &Act, roots: &[std::path::PathBuf], is_dir: &dyn Fn(&std::path::Path) -> bool) -> Option<String> {
    match act {
        Act::File { path, folder: true } => Some(path.clone()),
        Act::Place(Place::Open { target, .. }) => {
            (target.to_ascii_lowercase().starts_with("shell:::") || is_dir(std::path::Path::new(target))).then(|| target.clone())
        }
        Act::Folder { key } => roots.iter().map(|r| r.join(key)).find(|p| is_dir(p)).map(|p| p.to_string_lossy().into_owned()),
        _ => None,
    }
}

/// Records the list's extent and moves its rows by the offset, kept between 0 and the end.
fn finish_list(out: &mut Layout, list: List) {
    let mut s = Scroll { view: list.view, content: list.y, offset: 0.0 };
    s.offset = if list.offset.is_finite() { list.offset.clamp(0.0, s.max_offset()) } else { 0.0 };
    let shift = s.offset;
    for row in out.rows.iter_mut().filter(|r| r.scrolls) {
        row.rect.t -= shift;
        row.rect.b -= shift;
    }
    for d in &mut out.list_decos {
        let rect = match d {
            Deco::Separator(r) | Deco::Header { rect: r, .. } | Deco::Note { rect: r, .. } => r,
        };
        rect.t -= shift;
        rect.b -= shift;
    }
    out.scroll = Some(s);
}

/// The folder icon of the All programs list.
pub const FOLDER_ICON: &str = "shell:Programs";

/// Whether a row is in the left column (programs and results) rather than the places.
pub fn in_left_column(row: &Row) -> bool {
    !matches!(row.style, Style::Place { .. } | Style::Footer)
}

/// Rows the arrow keys move through, in order: the left column, then the right.
pub fn focus_order(layout: &Layout) -> Vec<usize> {
    let mut v: Vec<usize> = (0..layout.rows.len()).filter(|&i| in_left_column(&layout.rows[i])).collect();
    v.extend((0..layout.rows.len()).filter(|&i| matches!(layout.rows[i].style, Style::Place { .. })));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Folders, places};

    fn entries(n: usize, prefix: &str) -> Vec<Entry> {
        (0..n).map(|i| Entry { name: format!("{prefix} {i}"), target: format!(r"C:\{prefix}{i}.exe") }).collect()
    }

    fn all_places() -> Vec<Place> {
        places(&Folders {
            documents: Some("D".into()),
            pictures: Some("P".into()),
            music: Some("M".into()),
            downloads: Some("W".into()),
            windows_manager: Some("X".into()),
        })
    }

    /// What shows of each visible row: scrolling rows cut to the list's view.
    fn shown(lay: &Layout) -> Vec<(String, Rect)> {
        (0..lay.rows.len())
            .filter(|&i| lay.visible(i))
            .map(|i| {
                let r = &lay.rows[i];
                let mut rect = r.rect;
                if let (true, Some(s)) = (r.scrolls, lay.scroll) {
                    rect.t = rect.t.max(s.view.t);
                    rect.b = rect.b.min(s.view.b);
                }
                (r.title.clone(), rect)
            })
            .collect()
    }

    fn assert_sane(lay: &Layout) {
        let full = Rect::new(0.0, 0.0, WIDTH, HEIGHT);
        let rows = shown(lay);
        for (a, (ta, ra)) in rows.iter().enumerate() {
            assert!(ra.l >= full.l && ra.r <= full.r && ra.t >= full.t && ra.b <= full.b, "{ta} {ra:?} outside");
            assert!(!ra.overlaps(&SEARCH_BOX), "{ta} overlaps the search box");
            for (tb, rb) in &rows[a + 1..] {
                assert!(!ra.overlaps(rb), "{ta} overlaps {tb}");
            }
        }
    }

    #[test]
    fn the_normal_menu_has_the_windows_xp_arrangement_and_fits() {
        let pins = vec![Pin { target: r"C:\a.exe".into(), name: "A".into() }, Pin { target: r"C:\b.exe".into(), name: "B".into() }];
        let frequent = entries(30, "Often");
        let places = all_places();
        let lay = layout(&Input { pins: &pins, frequent: &frequent, places: &places, ..Default::default() });
        assert_sane(&lay);
        let titles: Vec<&str> = lay.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(&titles[..2], ["A", "B"]);
        assert!(titles.contains(&"All programs"));
        // As many frequent programs as fit, never into All programs.
        let shown = lay.rows.iter().filter(|r| r.style == Style::Frequent).count();
        assert!((5..30).contains(&shown), "{shown}");
        let all = lay.rows.iter().find(|r| r.act == Act::AllPrograms).unwrap();
        assert!(all.rect.b <= LEFT.b && all.chevron);
        // Every place shown; the first group bold.
        assert_eq!(lay.rows.iter().filter(|r| matches!(r.style, Style::Place { .. })).count(), 13);
        assert_eq!(lay.rows.iter().filter(|r| r.style == Style::Place { strong: true }).count(), 7);
        // Sign out and Power in the footer.
        assert!(lay.rows.iter().any(|r| r.act == Act::SignOut && FOOTER.contains(r.rect.l, r.rect.t)));
        assert!(lay.rows.iter().any(|r| r.act == Act::Power && FOOTER.contains(r.rect.l, r.rect.t)));
        assert_eq!(lay.hit(all.rect.l + 5.0, all.rect.t + 5.0).map(|i| &lay.rows[i].act), Some(&Act::AllPrograms));
        assert_eq!(lay.hit(1.0, 1.0), None);
    }

    #[test]
    fn searching_replaces_the_left_column_with_results() {
        let programs = entries(9, "Prog");
        let files: Vec<Found> = (0..30).map(|i| Found { folder: i == 0, path: format!(r"C:\Data\Reports\report {i}.txt") }).collect();
        let places = all_places();
        let pins = vec![Pin { target: r"C:\a.exe".into(), name: "Pinned".into() }];
        let lay = layout(&Input { pins: &pins, query: "rep", programs: &programs, files: &files, places: &places, ..Default::default() });
        assert_sane(&lay);
        assert!(!lay.rows.iter().any(|r| r.title == "Pinned" || r.act == Act::AllPrograms));
        // Every result is listed; the list scrolls to reach them.
        assert_eq!(lay.rows.iter().filter(|r| r.style == Style::Program).count(), 9);
        let file_rows: Vec<&Row> = lay.rows.iter().filter(|r| r.style == Style::File).collect();
        assert_eq!(file_rows.len(), 30);
        let scroll = lay.scroll.unwrap();
        assert!(scroll.content > scroll.view.height() && scroll.thumb().is_some());
        let last = lay.rows.iter().rposition(|r| r.style == Style::File).unwrap();
        assert!(!lay.visible(last));
        let to_end = layout(&Input { pins: &pins, query: "rep", programs: &programs, files: &files, places: &places, scroll: 1e9, ..Default::default() });
        assert_sane(&to_end);
        assert!(to_end.visible(last) && to_end.rows[last].rect.b <= scroll.view.b + 0.01);
        assert_eq!(to_end.scroll.unwrap().offset, scroll.max_offset());
        assert_eq!(file_rows[0].title, "report 0.txt");
        assert_eq!(file_rows[0].subtitle.as_deref(), Some(r"C:\Data\Reports"));
        // The right column stays.
        assert!(lay.rows.iter().any(|r| matches!(r.style, Style::Place { .. })));
        // Arrow keys start in the results.
        assert_eq!(lay.rows[focus_order(&lay)[0]].style, Style::Program);
    }

    #[test]
    fn search_notes_explain_empty_and_pending_results() {
        let note = |i: &Input| {
            let lay = layout(i);
            lay.decos.iter().chain(&lay.list_decos).find_map(|d| match d {
                Deco::Note { text, .. } => Some(text.clone()),
                _ => None,
            })
        };
        assert_eq!(note(&Input { query: "zz", ..Default::default() }).unwrap(), "Nothing matches “zz”.");
        assert_eq!(note(&Input { query: "zz", searching: true, ..Default::default() }).unwrap(), "Searching files…");
        assert_eq!(note(&Input { query: "zz", file_note: Some("File search is off"), ..Default::default() }).unwrap(), "File search is off");
    }

    #[test]
    fn paths_split_into_name_and_folder() {
        assert_eq!(split_path(r"C:\a\b.txt"), ("b.txt".into(), r"C:\a".into()));
        assert_eq!(split_path(r"C:\a\"), ("a".into(), r"C:".into()));
        assert_eq!(split_path(r"C:\x.txt"), ("x.txt".into(), r"C:".into()));
    }

    fn tree(n: usize) -> Vec<TreeItem> {
        let mut v = vec![TreeItem { name: "Accessories".into(), depth: 0, kind: TreeKind::Folder { key: "Accessories".into(), open: true } }];
        v.push(TreeItem { name: "Paint".into(), depth: 1, kind: TreeKind::Program { target: r"C:\Paint.lnk".into() } });
        v.extend((0..n).map(|i| TreeItem { name: format!("Program {i}"), depth: 0, kind: TreeKind::Program { target: format!(r"C:\p{i}.lnk") } }));
        v
    }

    #[test]
    fn all_programs_is_a_scrolling_list_with_back_at_its_foot() {
        let items = tree(60);
        let places = all_places();
        let pins = vec![Pin { target: r"C:\a.exe".into(), name: "Pinned".into() }];
        let lay = layout(&Input { pins: &pins, places: &places, all_programs: Some(&items), ..Default::default() });
        assert_sane(&lay);
        assert!(!lay.rows.iter().any(|r| r.title == "Pinned" || r.act == Act::AllPrograms));
        // Every item is a row; the list scrolls.
        let list: Vec<usize> = (0..lay.rows.len()).filter(|&i| lay.rows[i].scrolls).collect();
        assert_eq!(list.len(), 62);
        let first = &lay.rows[list[0]];
        assert_eq!((first.act.clone(), first.expand, first.style), (Act::Folder { key: "Accessories".into() }, Some(true), Style::Folder));
        assert!(lay.rows[list[1]].indent > first.indent);
        let s = lay.scroll.unwrap();
        assert!(s.content > s.view.height() && s.offset == 0.0);
        // Back sits below the list, where All programs was, and does not scroll.
        let back = lay.rows.iter().position(|r| r.act == Act::Back).unwrap();
        assert!(!lay.rows[back].scrolls && lay.rows[back].rect.t >= s.view.b);
        // Rows below the view are neither shown nor hit, even where they would lie under Back.
        let hidden = *list.last().unwrap();
        assert!(!lay.visible(hidden));
        let mid = lay.rows[back].rect;
        assert_eq!(lay.hit(mid.l + 40.0, (mid.t + mid.b) / 2.0), Some(back));
        // Arrow keys go through the list, then Back, then the places.
        let order = focus_order(&lay);
        assert_eq!(&order[..62], &list[..]);
        assert_eq!(order[62], back);
        assert!(matches!(lay.rows[order[63]].style, Style::Place { .. }));
    }

    #[test]
    fn scrolling_moves_the_rows_and_the_thumb_and_brings_rows_into_view() {
        let items = tree(60);
        let lay = layout(&Input { all_programs: Some(&items), ..Default::default() });
        let s = lay.scroll.unwrap();
        let last = lay.rows.iter().rposition(|r| r.scrolls).unwrap();
        // Showing the last row scrolls to the end, which puts it at the bottom of the view.
        let end = lay.offset_to_show(last).unwrap();
        assert_eq!(end, s.max_offset());
        let at_end = layout(&Input { all_programs: Some(&items), scroll: end, ..Default::default() });
        assert!(at_end.visible(last) && !at_end.visible(0));
        assert!((at_end.rows[last].rect.b - s.view.b).abs() < 0.01);
        assert_eq!(at_end.offset_to_show(last), None);
        // And back to the first.
        assert_eq!(at_end.offset_to_show(0), Some(0.0));
        let mid_row = &at_end.rows[last - 3];
        assert_eq!(at_end.hit(mid_row.rect.l + 40.0, mid_row.rect.t + 5.0), Some(last - 3));
        // The thumb runs from the top of the bar to its bottom, and dragging maps back.
        let (t0, t1) = (s.thumb().unwrap(), at_end.scroll.unwrap().thumb().unwrap());
        assert_eq!(t0.t, s.view.t);
        assert!((t1.b - s.view.b).abs() < 0.01);
        assert!((s.offset_for_thumb(t1.t) - s.max_offset()).abs() < 0.01);
        assert_eq!(s.offset_for_thumb(s.view.t - 50.0), 0.0);
        // The bar is not a row.
        assert_eq!(lay.hit(s.view.r - 3.0, s.view.t + 5.0), None);
        // A short list has no bar.
        let short = tree(2);
        assert_eq!(layout(&Input { all_programs: Some(&short), ..Default::default() }).scroll.unwrap().thumb(), None);
    }

    #[test]
    fn folders_get_the_windows_context_menu() {
        use std::path::{Path, PathBuf};
        let dirs = [r"C:\Users\me\Documents", r"C:\All\Programs\Games", r"C:\Me\Programs\Tools", r"C:\All\Programs\Tools"];
        let is_dir = |p: &Path| dirs.iter().any(|d| Path::new(d) == p);
        let roots = [PathBuf::from(r"C:\Me\Programs"), PathBuf::from(r"C:\All\Programs")];
        let folder = |a: Act| shell_folder(&a, &roots, &is_dir);
        assert_eq!(folder(Act::File { path: r"D:\x".into(), folder: true }).as_deref(), Some(r"D:\x"));
        assert_eq!(folder(Act::File { path: r"D:\x.txt".into(), folder: false }), None);
        let place = |t: &str| Act::Place(Place::Open { label: "x".into(), target: t.into() });
        assert_eq!(folder(place(r"C:\Users\me\Documents")).as_deref(), Some(r"C:\Users\me\Documents"));
        assert_eq!(folder(place(crate::model::THIS_PC)).as_deref(), Some(crate::model::THIS_PC));
        assert_eq!(folder(place(crate::model::DEFAULT_APPS)), None);
        assert_eq!(folder(place(r"C:\Program Files\WM\windows-manager.exe")), None);
        // A Start menu folder is found in whichever root has it, yours first.
        assert_eq!(folder(Act::Folder { key: "Games".into() }).as_deref(), Some(r"C:\All\Programs\Games"));
        assert_eq!(folder(Act::Folder { key: "Tools".into() }).as_deref(), Some(r"C:\Me\Programs\Tools"));
        assert_eq!(folder(Act::Folder { key: "Gone".into() }), None);
        assert_eq!(folder(Act::Launch { target: r"C:\a.exe".into(), name: "a".into(), pinned: false, frequent: false }), None);
    }
}
