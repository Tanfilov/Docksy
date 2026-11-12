//! Window previews: hovering an app button that has open windows shows a strip of
//! live thumbnails next to it, one card per window, like Windows' taskbar. Click a
//! card to switch to that window; the × (or a middle click) closes it.
//!
//! The thumbnails are drawn by DWM itself (`DwmRegisterThumbnail`), straight into
//! our popup, so they stay live and cost us nothing to render. The popup never takes
//! focus: a click on a card must leave the focus free for the window it activates.

use std::{collections::HashMap, rc::Rc};

use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::{
        Direct2D::{
            Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_COLOR_F},
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ROUNDED_RECT,
            ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget,
        },
        DirectWrite::{
            DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
            DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING,
            DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteFactory,
            IDWriteTextFormat,
        },
        Dwm::{
            DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY,
            DWM_TNP_VISIBLE, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail,
            DwmUpdateThumbnailProperties,
        },
        Gdi::InvalidateRect,
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, HWND_TOPMOST, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos, ShowWindow,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    },
};
use windows::core::w;

use crate::{
    apps::AppWindow,
    bar::{cached_bitmap, ensure_target, rf},
    config::{Config, Position},
    icons::Image,
    util::parse_color,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PreviewHit {
    /// index into the cards
    Window(usize),
    /// the card's × button
    Close(usize),
}

struct Card {
    hwnd: HWND,
    title: String,
    /// DWM thumbnail handle (0 = none: the window can't be previewed)
    thumb: isize,
    rect: D2D_RECT_F,
    close: D2D_RECT_F,
}

/// Where the popup was opened from (screen rects).
#[derive(Clone, Copy)]
struct Anchor {
    icon: RECT,
    bar: RECT,
    monitor: RECT,
    scale: f32,
    pos: Position,
}

pub struct Preview {
    pub hwnd: HWND,
    rt: Option<ID2D1HwndRenderTarget>,
    bitmaps: HashMap<u64, ID2D1Bitmap>,
    pub open: bool,
    /// key of the app group shown
    pub key: String,
    app_icon: Option<Rc<Image>>,
    cards: Vec<Card>,
    anchor: Option<Anchor>,
    size: (i32, i32),
    origin: (i32, i32),
    pub hover: Option<PreviewHit>,
    pub pressed: Option<PreviewHit>,
    pub tracking: bool,
}

impl Preview {
    pub fn new(hinst: windows::Win32::Foundation::HINSTANCE) -> Option<Preview> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("DocksyPreview"),
                w!("Docksy window previews"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst),
                None,
            )
        }
        .ok()?;
        Some(Preview {
            hwnd,
            rt: None,
            bitmaps: HashMap::new(),
            open: false,
            key: String::new(),
            app_icon: None,
            cards: Vec::new(),
            anchor: None,
            size: (1, 1),
            origin: (0, 0),
            hover: None,
            pressed: None,
            tracking: false,
        })
    }

    /// Opens (or moves) the popup for an app's windows. `icon`, `bar` and `monitor`
    /// are screen rects; `windows` are the group's windows, most recent first.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        cfg: &Config,
        key: &str,
        windows: &[AppWindow],
        app_icon: Option<Rc<Image>>,
        icon: RECT,
        bar: RECT,
        monitor: RECT,
        scale: f32,
    ) {
        self.anchor = Some(Anchor { icon, bar, monitor, scale, pos: cfg.position });
        if !self.open || self.key != key {
            self.unregister();
            self.hover = None;
            self.pressed = None;
        }
        self.key = key.to_string();
        self.app_icon = app_icon;
        if !self.open {
            crate::backdrop::apply(self.hwnd, cfg, true);
        }
        self.open = true;
        self.update(windows);
    }

    /// Follows changes to the shown app's windows (one closed, a title changed).
    /// Hides the popup when none are left.
    pub fn update(&mut self, windows: &[AppWindow]) {
        if !self.open {
            return;
        }
        // a stable order, not the z-order: cards must not jump around while the mouse
        // is over them. Cards already shown keep their place; new windows go last,
        // oldest first (window handles grow with creation, roughly).
        let mut list: Vec<&AppWindow> = self
            .cards
            .iter()
            .filter_map(|c| windows.iter().find(|w| w.hwnd == c.hwnd))
            .collect();
        let mut new: Vec<&AppWindow> = windows.iter().filter(|w| !list.iter().any(|l| l.hwnd == w.hwnd)).collect();
        new.sort_by_key(|w| w.hwnd.0 as usize);
        list.extend(new);
        if list.is_empty() {
            self.hide();
            return;
        }
        let same = list.len() == self.cards.len() && list.iter().zip(&self.cards).all(|(w, c)| w.hwnd == c.hwnd);
        if same {
            for (w, c) in list.iter().zip(self.cards.iter_mut()) {
                c.title = w.title.clone();
            }
            self.invalidate();
            return;
        }
        // keep the thumbnails of windows that are still there
        let mut old: HashMap<isize, isize> = self.cards.drain(..).map(|c| (c.hwnd.0 as isize, c.thumb)).collect();
        for w in list {
            let thumb = old
                .remove(&(w.hwnd.0 as isize))
                .unwrap_or_else(|| unsafe { DwmRegisterThumbnail(self.hwnd, w.hwnd) }.unwrap_or(0));
            self.cards.push(Card {
                hwnd: w.hwnd,
                title: w.title.clone(),
                thumb,
                rect: rf(0.0, 0.0, 0.0, 0.0),
                close: rf(0.0, 0.0, 0.0, 0.0),
            });
        }
        for (_, t) in old {
            if t != 0 {
                unsafe {
                    let _ = DwmUnregisterThumbnail(t);
                }
            }
        }
        if self.hover.is_some_and(|h| hit_index(h) >= self.cards.len()) {
            self.hover = None;
        }
        self.relayout();
    }

    fn unregister(&mut self) {
        for c in self.cards.drain(..) {
            if c.thumb != 0 {
                unsafe {
                    let _ = DwmUnregisterThumbnail(c.thumb);
                }
            }
        }
    }

    pub fn hide(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.hover = None;
        self.pressed = None;
        self.tracking = false;
        self.key.clear();
        self.unregister();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// Card size and grid, popup position, and where DWM draws each thumbnail.
    fn relayout(&mut self) {
        let Some(a) = self.anchor else { return };
        let s = a.scale;
        let n = self.cards.len();
        let pad = 8.0 * s;
        let gap = 4.0 * s;
        let title_h = 32.0 * s;
        let edge = 8.0 * s; // between the thumbnail and the card's sides
        let horizontal = matches!(a.pos, Position::Bottom | Position::Top);
        // room on the monitor, beside the bar
        let (bar_w, bar_h) = ((a.bar.right - a.bar.left) as f32, (a.bar.bottom - a.bar.top) as f32);
        let avail_w = (a.monitor.right - a.monitor.left) as f32 - 16.0 * s - if horizontal { 0.0 } else { bar_w };
        let avail_h = (a.monitor.bottom - a.monitor.top) as f32 - 16.0 * s - if horizontal { bar_h } else { 0.0 };

        // thumbnails 16:9-ish, shrunk when many windows don't fit in one line
        let (mut tw, mut th) = (224.0 * s, 126.0 * s);
        let min_tw = 128.0 * s;
        let card = |tw: f32, th: f32| (tw + 2.0 * edge, title_h + th + edge);
        let per_line = |len: f32, avail: f32| (((avail - 2.0 * pad + gap) / (len + gap)).floor() as usize).max(1);
        let (cw, ch) = card(tw, th);
        let fits = if horizontal { per_line(cw, avail_w) } else { per_line(ch, avail_h) };
        if fits < n {
            // shrink until one line fits, but not below the minimum size
            let (len, avail) = if horizontal { (cw, avail_w) } else { (ch, avail_h) };
            let want = (avail - 2.0 * pad - (n as f32 - 1.0) * gap) / n as f32;
            let k = (want / len).clamp(min_tw / tw, 1.0);
            tw *= k;
            th *= k;
        }
        let (cw, ch) = card(tw, th);
        let (cols, rows) = if horizontal {
            let cols = per_line(cw, avail_w).min(n);
            (cols, n.div_ceil(cols))
        } else {
            let rows = per_line(ch, avail_h).min(n);
            (n.div_ceil(rows), rows)
        };
        let w = (2.0 * pad + cols as f32 * cw + (cols as f32 - 1.0) * gap).round() as i32;
        let h = (2.0 * pad + rows as f32 * ch + (rows as f32 - 1.0) * gap).round() as i32;

        let space = (8.0 * s).round() as i32;
        let (cx, cy) = ((a.icon.left + a.icon.right) / 2, (a.icon.top + a.icon.bottom) / 2);
        let (mut x, mut y) = match a.pos {
            Position::Bottom => (cx - w / 2, a.bar.top - space - h),
            Position::Top => (cx - w / 2, a.bar.bottom + space),
            Position::Left => (a.bar.right + space, cy - h / 2),
            Position::Right => (a.bar.left - space - w, cy - h / 2),
        };
        x = x.clamp(a.monitor.left + space, (a.monitor.right - space - w).max(a.monitor.left));
        y = y.clamp(a.monitor.top + space, (a.monitor.bottom - space - h).max(a.monitor.top));

        let close_sz = 28.0 * s;
        for (k, c) in self.cards.iter_mut().enumerate() {
            let (col, row) = if horizontal { (k % cols, k / cols) } else { (k / rows, k % rows) };
            let l = pad + col as f32 * (cw + gap);
            let t = pad + row as f32 * (ch + gap);
            c.rect = rf(l, t, l + cw, t + ch);
            let cm = (title_h - close_sz) / 2.0;
            c.close = rf(c.rect.right - cm - close_sz, t + cm, c.rect.right - cm, t + cm + close_sz);
            if c.thumb == 0 {
                continue;
            }
            // fit the window's shape into the thumbnail area, centered
            let area = rf(l + edge, t + title_h, l + edge + tw, t + title_h + th);
            let (sw, sh) = unsafe { DwmQueryThumbnailSourceSize(c.thumb) }
                .map(|sz| (sz.cx as f32, sz.cy as f32))
                .unwrap_or((tw, th));
            let k = if sw > 0.0 && sh > 0.0 { (tw / sw).min(th / sh).min(1.0) } else { 1.0 };
            let (dw, dh) = if sw > 0.0 && sh > 0.0 { (sw * k, sh * k) } else { (tw, th) };
            let (ax, ay) = ((area.left + area.right) / 2.0, (area.top + area.bottom) / 2.0);
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: RECT {
                    left: (ax - dw / 2.0).round() as i32,
                    top: (ay - dh / 2.0).round() as i32,
                    right: (ax + dw / 2.0).round() as i32,
                    bottom: (ay + dh / 2.0).round() as i32,
                },
                opacity: 255,
                fVisible: true.into(),
                fSourceClientAreaOnly: false.into(),
                ..Default::default()
            };
            unsafe {
                let _ = DwmUpdateThumbnailProperties(c.thumb, &props);
            }
        }
        self.size = (w, h);
        self.origin = (x, y);
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
        }
        self.invalidate();
    }

    pub fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hit_test(&self, x: i32, y: i32) -> Option<PreviewHit> {
        let (x, y) = (x as f32, y as f32);
        let inside = |r: &D2D_RECT_F| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        let k = self.cards.iter().position(|c| inside(&c.rect))?;
        Some(if inside(&self.cards[k].close) { PreviewHit::Close(k) } else { PreviewHit::Window(k) })
    }

    /// The window a hit belongs to.
    pub fn window_of(&self, hit: PreviewHit) -> Option<HWND> {
        self.cards.get(hit_index(hit)).map(|c| c.hwnd)
    }

    /// Whether a screen point keeps the popup open: over it, over the app button,
    /// or on the way between the two.
    pub fn holds(&self, pt: POINT) -> bool {
        let Some(a) = self.anchor else { return false };
        let popup = RECT {
            left: self.origin.0,
            top: self.origin.1,
            right: self.origin.0 + self.size.0,
            bottom: self.origin.1 + self.size.1,
        };
        let corridor = if matches!(a.pos, Position::Bottom | Position::Top) {
            RECT { top: popup.top.min(a.icon.top), bottom: popup.bottom.max(a.icon.bottom), ..a.icon }
        } else {
            RECT { left: popup.left.min(a.icon.left), right: popup.right.max(a.icon.right), ..a.icon }
        };
        let inside = |r: &RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
        inside(&popup) || inside(&corridor)
    }

    pub fn reset_target(&mut self) {
        self.rt = None;
        self.bitmaps.clear();
    }

    fn format(dw: &IDWriteFactory, font: windows::core::PCWSTR, size: f32, align: DWRITE_TEXT_ALIGNMENT) -> Option<IDWriteTextFormat> {
        unsafe {
            let f = dw
                .CreateTextFormat(
                    font,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!(""),
                )
                .ok()?;
            let _ = f.SetTextAlignment(align);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            if let Ok(sign) = dw.CreateEllipsisTrimmingSign(&f) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = f.SetTrimming(&trimming, &sign);
            }
            Some(f)
        }
    }

    /// Draws the cards: background, title, app icon and the × button. DWM draws the
    /// thumbnails on top, in the rects set by `relayout`.
    pub fn paint(&mut self, d2d: &ID2D1Factory, dw: &IDWriteFactory, cfg: &Config, focused: HWND) {
        if !self.open {
            return;
        }
        let size = D2D_SIZE_U { width: self.size.0.max(1) as u32, height: self.size.1.max(1) as u32 };
        let Some(rt) = ensure_target(&mut self.rt, d2d, self.hwnd, size) else { return };
        let s = self.anchor.map(|a| a.scale).unwrap_or(1.0);
        let fs = cfg.font_size * s;
        let (Some(title_fmt), Some(glyph_fmt)) = (
            Self::format(dw, w!("Segoe UI Variable Text"), fs * 0.9, DWRITE_TEXT_ALIGNMENT_LEADING),
            Self::format(dw, w!("Segoe Fluent Icons"), fs * 0.75, DWRITE_TEXT_ALIGNMENT_CENTER),
        ) else {
            return;
        };
        let text = parse_color(&cfg.text);
        let hover = parse_color(&cfg.hover);
        let card_bg = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.05 };
        let close_red = D2D1_COLOR_F { r: 0.77, g: 0.17, b: 0.11, a: 1.0 };
        let accent = parse_color(&cfg.accent);
        let brush = |c: D2D1_COLOR_F| unsafe { rt.CreateSolidColorBrush(&c, None) }.ok();
        let (Some(b_text), Some(b_hover), Some(b_card), Some(b_red), Some(b_accent)) =
            (brush(text), brush(hover), brush(card_bg), brush(close_red), brush(accent))
        else {
            return;
        };
        let radius = 6.0 * s;
        let icon_sz = (16.0 * s).round();
        let mut used = std::collections::HashSet::new();
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&crate::backdrop::clear_color(cfg)));
            for (k, c) in self.cards.iter().enumerate() {
                let over = self.hover.is_some_and(|h| hit_index(h) == k);
                let rr = D2D1_ROUNDED_RECT { rect: c.rect, radiusX: radius, radiusY: radius };
                rt.FillRoundedRectangle(&rr, if over { &b_hover } else { &b_card });
                if c.hwnd == focused {
                    // the window that has focus, like the bar's indicator
                    let mid = (c.rect.left + c.rect.right) / 2.0;
                    let half = 12.0 * s;
                    let bar = rf(mid - half, c.rect.bottom - 3.0 * s, mid + half, c.rect.bottom - 1.0 * s);
                    rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar, radiusX: s, radiusY: s }, &b_accent);
                }
                let title_top = c.close.top;
                let title_bottom = c.close.bottom;
                let mut tx = c.rect.left + 10.0 * s;
                if let Some(img) = self.app_icon.clone() {
                    if let Some(bmp) = cached_bitmap(&mut self.bitmaps, &rt, &img) {
                        used.insert(img.id);
                        let (src, dst) = img.fit(tx + icon_sz / 2.0, (title_top + title_bottom) / 2.0, icon_sz);
                        rt.DrawBitmap(&bmp, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&src));
                    }
                    tx += icon_sz + 8.0 * s;
                }
                let right = if over { c.close.left - 4.0 * s } else { c.rect.right - 10.0 * s };
                let t: Vec<u16> = c.title.encode_utf16().collect();
                rt.DrawText(
                    &t,
                    &title_fmt,
                    &rf(tx, title_top, right, title_bottom),
                    &b_text,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                if over {
                    if self.hover == Some(PreviewHit::Close(k)) {
                        let cr = D2D1_ROUNDED_RECT { rect: c.close, radiusX: 4.0 * s, radiusY: 4.0 * s };
                        rt.FillRoundedRectangle(&cr, &b_red);
                    }
                    let g: Vec<u16> = "\u{E8BB}".encode_utf16().collect();
                    rt.DrawText(&g, &glyph_fmt, &c.close, &b_text, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                }
            }
            if rt.EndDraw(None, None).is_err() {
                self.reset_target();
            }
        }
        self.bitmaps.retain(|id, _| used.contains(id));
    }
}

fn hit_index(h: PreviewHit) -> usize {
    match h {
        PreviewHit::Window(k) | PreviewHit::Close(k) => k,
    }
}
