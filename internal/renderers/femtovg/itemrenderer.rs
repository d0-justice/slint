// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use euclid::approxeq::ApproxEq;
use femtovg::Transform2D;
use i_slint_core::graphics::boxshadowcache::BoxShadowCache;
use i_slint_core::graphics::euclid::num::Zero;
use i_slint_core::graphics::euclid::{self};
use i_slint_core::graphics::rendering_metrics_collector::RenderingMetrics;
use i_slint_core::graphics::{FontRequest, IntRect, Point, Size};
use i_slint_core::item_rendering::{
    CachedRenderingData, HasFont, ItemCache, ItemRenderer, PlainOrStyledText,
    RenderBorderRectangle, RenderImage, RenderRectangle, RenderString, RenderText,
};
use i_slint_core::items::{
    self, Clip, FillRule, ImageRendering, ImageTiling, ItemRc, Layer, Opacity, RenderingResult,
    TextHorizontalAlignment, TextOverflow, TextStrokeStyle, TextVerticalAlignment, TextWrap,
};
use i_slint_core::lengths::{
    LogicalBorderRadius, LogicalLength, LogicalPoint, LogicalRect, LogicalSize, LogicalVector,
    RectLengths, ScaleFactor, logical_size_from_api,
};
use i_slint_core::model::Model;
use i_slint_core::textlayout::sharedparley::{self, GlyphRenderer, fontique, parley};
use i_slint_core::{Brush, Color, ImageInner, SharedString};

use crate::images::TextureImporter;

use super::PhysicalSize;
use super::images::{Texture, TextureCacheKey};
use super::{PhysicalBorderRadius, PhysicalLength, PhysicalPoint, PhysicalRect, font_cache};

static EASY_AGENT_CONSOLE_VIEW_PANIC_FIRED: AtomicBool = AtomicBool::new(false);
static EASY_AGENT_CONSOLE_VIEW_FONT_DIAG_FIRED: AtomicBool = AtomicBool::new(false);
static EASY_AGENT_CONSOLE_VIEW_FINAL_FONT_DATA_DIAG_FIRED: AtomicBool = AtomicBool::new(false);
thread_local! {
    static CONSOLE_VIEW_FIXED_CELL_ADVANCE: Cell<Option<f32>> = const { Cell::new(None) };
}

type FemtovgBoxShadowCache<R> = BoxShadowCache<ItemGraphicsCacheEntry<R>>;

enum ConsoleViewMvpCommand {
    FillRect { x: f32, y: f32, width: f32, height: f32, color: Color },
    DrawTextLine { row: usize, text: SharedString, color: Color },
    DrawCursor { col: usize, row: usize, color: Color },
}

const CONSOLE_CELL_FLAG_WIDE: i32 = 1 << 0;
const CONSOLE_CELL_FLAG_HIDDEN: i32 = 1 << 3;
const CONSOLE_CELL_FLAG_STRIKEOUT: i32 = 1 << 4;
const CONSOLE_CELL_FLAG_UNDERLINE: i32 = 1 << 5;

enum ConsoleViewStructuredCommand {
    FillRect { x: f32, y: f32, width: f32, height: f32, color: Color },
    DrawCellText { col: usize, row: usize, text: SharedString, color: Color },
    DrawDecoration { col: usize, row: usize, cols: usize, color: Color, underline: bool },
    DrawCursor { col: usize, row: usize, width_cols: usize, color: Color, shape: i32 },
}

enum ConsoleViewBatchCommand {
    FillRect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Color,
    },
    FillSelection {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Color,
    },
    DrawText {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        text: SharedString,
        color: Color,
        terminal_glyph_id: SharedString,
        terminal_glyph_fallback: i32,
    },
    DrawLine {
        x: f32,
        y: f32,
        width: f32,
        color: Color,
    },
    DrawCursor {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Color,
        shape: i32,
    },
    ScrollViewport,
}

#[derive(Clone)]
struct TerminalGlyphMetadata {
    id: SharedString,
    fallback: i32,
}

#[derive(Default)]
struct ConsoleViewGlyphRunObservation {
    draw_count: i32,
    glyph_count: i32,
    metadata_consumed: bool,
    atlas_instance_present: bool,
    atlas_generation: i32,
    atlas_rebuild_count: i32,
    atlas_texture_count: i32,
    atlas_rendered_glyph_count: i32,
    atlas_upload_count: i32,
    atlas_texture_alloc_count: i32,
    font_cache_lookup_delta: i32,
    font_cache_insert_delta: i32,
    font_cache_font_count: i32,
    text_context_observed: bool,
    glyph_baseline_y: f32,
    glyph_cell_y: f32,
    glyph_cell_height: f32,
    glyph_last_cell_y: f32,
    selection_cell_y: f32,
    selection_cell_height: f32,
    selection_last_cell_y: f32,
    cursor_cell_y: f32,
    cursor_cell_height: f32,
    cursor_last_cell_y: f32,
    fixed_cell_advance_enabled: bool,
    fixed_cell_advance: f32,
}

struct ConsoleViewText {
    text: SharedString,
    color: Brush,
    font_request: FontRequest,
}

impl HasFont for ConsoleViewText {
    fn font_request(self: Pin<&Self>, _self_rc: &ItemRc) -> FontRequest {
        self.font_request.clone()
    }
}

impl RenderString for ConsoleViewText {
    fn text(self: Pin<&Self>) -> PlainOrStyledText {
        PlainOrStyledText::Plain(self.text.clone())
    }
}

impl RenderText for ConsoleViewText {
    fn target_size(self: Pin<&Self>) -> LogicalSize {
        LogicalSize::default()
    }

    fn color(self: Pin<&Self>) -> Brush {
        self.color.clone()
    }

    fn alignment(self: Pin<&Self>) -> (TextHorizontalAlignment, TextVerticalAlignment) {
        (TextHorizontalAlignment::Left, TextVerticalAlignment::Top)
    }

    fn wrap(self: Pin<&Self>) -> TextWrap {
        TextWrap::NoWrap
    }

    fn overflow(self: Pin<&Self>) -> TextOverflow {
        TextOverflow::Clip
    }

    fn stroke(self: Pin<&Self>) -> (Brush, LogicalLength, TextStrokeStyle) {
        Default::default()
    }

    fn is_markdown(self: Pin<&Self>) -> bool {
        false
    }

    fn link_color(self: Pin<&Self>) -> Color {
        Default::default()
    }
}

fn console_view_font_request(item: Pin<&items::ConsoleView>, item_rc: &ItemRc) -> FontRequest {
    items::WindowItem::resolved_font_request(
        item_rc,
        item.font_family(),
        0,
        item.font_size(),
        LogicalLength::default(),
        false,
    )
}

const CONSOLE_BATCH_KIND_FILL_BACKGROUND: i32 = 1;
const CONSOLE_BATCH_KIND_DRAW_GLYPH: i32 = 2;
const CONSOLE_BATCH_KIND_DRAW_DECORATION: i32 = 3;
const CONSOLE_BATCH_KIND_FILL_SELECTION: i32 = 4;
const CONSOLE_BATCH_KIND_SCROLL_VIEWPORT: i32 = 5;
const CONSOLE_BATCH_KIND_DRAW_CURSOR: i32 = 6;
const CONSOLE_BATCH_KIND_FILL_SCROLLBAR_TRACK: i32 = 7;
const CONSOLE_BATCH_KIND_FILL_SCROLLBAR_THUMB: i32 = 8;
const CONSOLE_BATCH_KIND_FILL_LINK_HOVER: i32 = 9;

fn console_view_batch_commands(
    selection_background: Color,
    item: Pin<&items::ConsoleView>,
) -> Option<Vec<ConsoleViewBatchCommand>> {
    let kinds = item.batch_kinds();
    let count = kinds.row_count();
    if count == 0 {
        return None;
    }

    let xs = item.batch_xs();
    let ys = item.batch_ys();
    let widths = item.batch_widths();
    let heights = item.batch_heights();
    let colors = item.batch_colors();
    let texts = item.batch_texts();
    let glyph_ids = item.batch_glyph_ids();
    let glyph_fallbacks = item.batch_glyph_fallbacks();
    let flags = item.batch_flags();
    let mut commands = Vec::with_capacity(count);

    for index in 0..count {
        let Some(kind) = kinds.row_data(index) else {
            continue;
        };
        let x = xs.row_data(index).unwrap_or_default();
        let y = ys.row_data(index).unwrap_or_default();
        let width = widths.row_data(index).unwrap_or_default();
        let height = heights.row_data(index).unwrap_or_default();
        let color = colors.row_data(index).unwrap_or(item.foreground());
        let flags = flags.row_data(index).unwrap_or_default();

        match kind {
            CONSOLE_BATCH_KIND_FILL_BACKGROUND => {
                commands.push(ConsoleViewBatchCommand::FillRect { x, y, width, height, color });
            }
            CONSOLE_BATCH_KIND_DRAW_GLYPH => {
                let text = texts.row_data(index).unwrap_or_default();
                if !text.is_empty() {
                    commands.push(ConsoleViewBatchCommand::DrawText {
                        x,
                        y,
                        width,
                        height,
                        text,
                        color,
                        terminal_glyph_id: glyph_ids.row_data(index).unwrap_or_default(),
                        terminal_glyph_fallback: glyph_fallbacks
                            .row_data(index)
                            .unwrap_or_default(),
                    });
                }
            }
            CONSOLE_BATCH_KIND_DRAW_DECORATION => {
                commands.push(ConsoleViewBatchCommand::DrawLine { x, y, width, color });
            }
            CONSOLE_BATCH_KIND_FILL_SELECTION => {
                commands.push(ConsoleViewBatchCommand::FillSelection {
                    x,
                    y,
                    width,
                    height,
                    color: selection_background,
                });
            }
            CONSOLE_BATCH_KIND_SCROLL_VIEWPORT => {
                commands.push(ConsoleViewBatchCommand::ScrollViewport);
            }
            CONSOLE_BATCH_KIND_DRAW_CURSOR => {
                commands.push(ConsoleViewBatchCommand::DrawCursor {
                    x,
                    y,
                    width,
                    height,
                    color,
                    shape: flags & 0x03,
                });
            }
            CONSOLE_BATCH_KIND_FILL_SCROLLBAR_TRACK
            | CONSOLE_BATCH_KIND_FILL_SCROLLBAR_THUMB
            | CONSOLE_BATCH_KIND_FILL_LINK_HOVER => {
                commands.push(ConsoleViewBatchCommand::FillRect { x, y, width, height, color });
            }
            _ => {}
        }
    }

    Some(commands)
}

fn console_view_structured_commands(
    columns: usize,
    rows: usize,
    cell_width: f32,
    cell_height: f32,
    background: Color,
    fallback_foreground: Color,
    cursor_color: Color,
    item: Pin<&items::ConsoleView>,
) -> Option<Vec<ConsoleViewStructuredCommand>> {
    if !item.structured_mode() {
        return None;
    }
    let texts = item.cell_texts();
    let count = texts.row_count();

    let cell_rows = item.cell_rows();
    let cell_columns = item.cell_columns();
    let cell_foregrounds = item.cell_foregrounds();
    let cell_backgrounds = item.cell_backgrounds();
    let cell_flags = item.cell_flags();
    let mut commands = Vec::with_capacity(count * 3 + 2);

    commands.push(ConsoleViewStructuredCommand::FillRect {
        x: 0.,
        y: 0.,
        width: columns as f32 * cell_width,
        height: rows as f32 * cell_height,
        color: background,
    });

    for index in 0..count {
        let Some(text) = texts.row_data(index) else {
            continue;
        };
        let Some(row) = cell_rows.row_data(index) else {
            continue;
        };
        let Some(col) = cell_columns.row_data(index) else {
            continue;
        };
        let row = row.max(0) as usize;
        let col = col.max(0) as usize;
        if row >= rows || col >= columns {
            continue;
        }

        let flags = cell_flags.row_data(index).unwrap_or_default();
        let width_cols = if flags & CONSOLE_CELL_FLAG_WIDE != 0 { 2 } else { 1 };
        let width_cols = width_cols.min(columns.saturating_sub(col).max(1));
        let foreground = cell_foregrounds.row_data(index).unwrap_or(fallback_foreground);
        let cell_background = cell_backgrounds.row_data(index).unwrap_or(background);
        commands.push(ConsoleViewStructuredCommand::FillRect {
            x: col as f32 * cell_width,
            y: row as f32 * cell_height,
            width: width_cols as f32 * cell_width,
            height: cell_height,
            color: cell_background,
        });

        if flags & CONSOLE_CELL_FLAG_HIDDEN == 0 && !text.is_empty() {
            commands.push(ConsoleViewStructuredCommand::DrawCellText {
                col,
                row,
                text,
                color: foreground,
            });
            if flags & CONSOLE_CELL_FLAG_UNDERLINE != 0 {
                commands.push(ConsoleViewStructuredCommand::DrawDecoration {
                    col,
                    row,
                    cols: width_cols,
                    color: foreground,
                    underline: true,
                });
            }
            if flags & CONSOLE_CELL_FLAG_STRIKEOUT != 0 {
                commands.push(ConsoleViewStructuredCommand::DrawDecoration {
                    col,
                    row,
                    cols: width_cols,
                    color: foreground,
                    underline: false,
                });
            }
        }
    }

    if item.cursor_visible()
        && item.cursor_row() >= 0
        && item.cursor_column() >= 0
        && (item.cursor_row() as usize) < rows
        && (item.cursor_column() as usize) < columns
    {
        commands.push(ConsoleViewStructuredCommand::DrawCursor {
            row: item.cursor_row() as usize,
            col: item.cursor_column() as usize,
            width_cols: if item.cursor_wide() { 2 } else { 1 },
            color: cursor_color,
            shape: item.cursor_shape() & 0x03,
        });
    }

    Some(commands)
}

#[allow(clippy::too_many_arguments)]
fn console_view_mvp_commands(
    columns: usize,
    rows: usize,
    cell_width: f32,
    cell_height: f32,
    background: Color,
    foreground: Color,
    selection_background: Color,
    cursor_color: Color,
    has_focus: bool,
    text: SharedString,
    key_event_count: i32,
    wheel_event_count: i32,
) -> Vec<ConsoleViewMvpCommand> {
    let mut commands = Vec::new();
    commands.push(ConsoleViewMvpCommand::FillRect {
        x: 0.,
        y: 0.,
        width: columns as f32 * cell_width,
        height: rows as f32 * cell_height,
        color: background,
    });

    let scroll_offset = wheel_event_count.max(0) as usize;
    let line_capacity = columns.max(1);
    let mut logical_lines = Vec::new();
    let source = text.as_str();
    if source.is_empty() {
        logical_lines.push(SharedString::from("PowerShell MVP: click here and type a command"));
    } else {
        for raw_line in source.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
            let mut current = String::new();
            for ch in raw_line.chars() {
                if ch == '\t' {
                    current.push_str("    ");
                } else if !ch.is_control() || ch == '\u{8}' {
                    current.push(ch);
                }
                if current.chars().count() >= line_capacity {
                    logical_lines.push(SharedString::from(core::mem::take(&mut current)));
                }
            }
            logical_lines.push(SharedString::from(current));
        }
    }

    let selection_start = columns.min(4);
    let selection_end = columns.min(18);
    if rows > 3 && selection_end > selection_start {
        commands.push(ConsoleViewMvpCommand::FillRect {
            x: selection_start as f32 * cell_width,
            y: 2. * cell_height,
            width: (selection_end - selection_start) as f32 * cell_width,
            height: cell_height,
            color: selection_background,
        });
    }

    let visible_start = logical_lines.len().saturating_sub(rows + scroll_offset);
    let visible_end = (visible_start + rows).min(logical_lines.len());
    for (row, line) in logical_lines[visible_start..visible_end].iter().enumerate() {
        commands.push(ConsoleViewMvpCommand::DrawTextLine {
            row,
            text: line.clone(),
            color: foreground,
        });
    }

    let last_line_len =
        logical_lines.last().map(|line| line.as_str().chars().count()).unwrap_or_default();
    let cursor_col = last_line_len.min(columns.saturating_sub(1));
    let cursor_row =
        visible_end.saturating_sub(visible_start).saturating_sub(1).min(rows.saturating_sub(1));
    commands.push(ConsoleViewMvpCommand::DrawCursor {
        col: cursor_col,
        row: cursor_row,
        color: if has_focus && key_event_count >= 0 {
            cursor_color
        } else {
            Color::from_argb_u8(255, 98, 110, 126)
        },
    });

    commands
}

fn draw_console_view_rect<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    color: Color,
) {
    let mut canvas = renderer.canvas.borrow_mut();
    let mut path = femtovg::Path::new();
    path.rect(x, y, width, height);
    canvas.fill_path(&path, &femtovg::Paint::color(to_femtovg_color(&color)));
}

fn draw_console_view_rect_logical<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    color: Color,
) {
    let scale = renderer.scale_factor.get();
    draw_console_view_rect(renderer, x * scale, y * scale, width * scale, height * scale, color);
}

fn draw_console_view_text_cell<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    item: Pin<&items::ConsoleView>,
    item_rc: &ItemRc,
    size: LogicalSize,
    col: usize,
    row: usize,
    text: SharedString,
    color: Color,
) {
    let cell_height = item.cell_height().get().max(1.);
    renderer.save_state();
    renderer.translate(LogicalVector::new(
        col as f32 * item.cell_width().get(),
        row as f32 * cell_height,
    ));
    let font_request = console_view_font_request(item, item_rc);
    let baseline = console_view_text_baseline(renderer, &font_request, cell_height);
    let console_text = ConsoleViewText {
        text,
        color: Brush::from(color),
        font_request: font_request.clone(),
    };
    sharedparley::draw_text_with_line_height_and_baseline(
        renderer,
        std::pin::pin!(console_text),
        Some(item_rc),
        LogicalSize::from_lengths(
            LogicalLength::new(size.width.max(1.)),
            LogicalLength::new(cell_height.max(1.)),
        ),
        None,
        LogicalLength::new(cell_height.max(1.)),
        LogicalLength::new(baseline),
    );
    renderer.restore_state();
}

fn console_view_text_vertical_inset(cell_height: f32, font_size: f32) -> (f32, f32) {
    let _ = font_size;
    (cell_height.max(1.), 0.)
}

fn console_view_text_baseline<R: femtovg::Renderer + TextureImporter>(
    renderer: &GLItemRenderer<'_, R>,
    font_request: &FontRequest,
    cell_height: f32,
) -> f32 {
    let cell_height = cell_height.max(1.);
    let metrics = {
        let mut font_ctx = renderer.window().context().font_context().borrow_mut();
        sharedparley::font_metrics(&mut font_ctx, font_request.clone())
    };

    let baseline = if metrics.ascent > 0. || metrics.descent < 0. {
        cell_height + metrics.descent.floor()
    } else {
        cell_height
    };

    baseline.floor().clamp(1., cell_height.floor().max(1.))
}

fn draw_console_view_text_rect<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    font_request: FontRequest,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    text: SharedString,
    color: Color,
    terminal_glyph_metadata: Option<&TerminalGlyphMetadata>,
    glyph_run_observation: Option<&mut ConsoleViewGlyphRunObservation>,
) {
    let text_len = text.chars().count();
    let font_size = font_request.pixel_size.unwrap_or_default().get().max(1.);
    if !EASY_AGENT_CONSOLE_VIEW_FONT_DIAG_FIRED.swap(true, Ordering::AcqRel)
        && std::env::var_os("EASY_AGENT_CONSOLE_VIEW_FONT_DIAG").is_some()
    {
        let diag = {
            let mut font_ctx = renderer.window().context().font_context().borrow_mut();
            sharedparley::font_selection_diagnostics(&mut font_ctx, font_request.clone())
        };
        eprintln!(
            "easy-agent ConsoleView font diag: request_family={:?} font_size={} selected={:?}",
            font_request.family.as_ref().map(|family| family.to_string()),
            font_size,
            diag
        );
    }
    let (text_height, vertical_inset) = console_view_text_vertical_inset(height, font_size);
    let fixed_cell_advance = if text_len > 1
        && terminal_glyph_metadata.map(|metadata| metadata.fallback == 0).unwrap_or(false)
        && text
            .chars()
            .all(|ch| ch.is_ascii() && !ch.is_ascii_control() && !ch.is_whitespace())
    {
        Some((width / text_len as f32).max(1.))
    } else {
        None
    };
    renderer.save_state();
    renderer.translate(LogicalVector::new(x, y + vertical_inset));
    let baseline = console_view_text_baseline(renderer, &font_request, height);
    let console_text = ConsoleViewText {
        text,
        color: Brush::from(color),
        font_request: font_request.clone(),
    };
    let draw_text = |renderer: &mut GLItemRenderer<'_, R>| {
        sharedparley::draw_text_with_font_request_line_height_and_baseline(
            renderer,
            std::pin::pin!(console_text),
            font_request.clone(),
            LogicalSize::from_lengths(
                LogicalLength::new(width.max(1.)),
                LogicalLength::new(text_height.max(1.)),
            ),
            LogicalLength::new(height.max(1.)),
            LogicalLength::new(baseline),
        );
    };
    if let Some(cell_advance) = fixed_cell_advance {
        CONSOLE_VIEW_FIXED_CELL_ADVANCE.with(|slot| {
            let previous = slot.replace(Some(cell_advance * renderer.scale_factor.get()));
            draw_text(renderer);
            slot.set(previous);
        });
    } else {
        draw_text(renderer);
    }
    renderer.restore_state();
    if let Some(observation) = glyph_run_observation {
        observation.draw_count += 1;
        observation.glyph_count += (text_len as i32).max(1);
        if let Some(cell_advance) = fixed_cell_advance {
            observation.fixed_cell_advance_enabled = true;
            if observation.fixed_cell_advance <= 0. {
                observation.fixed_cell_advance = cell_advance;
            }
        }
        if observation.glyph_cell_height <= 0. {
            observation.glyph_baseline_y = y + vertical_inset + baseline;
            observation.glyph_cell_y = y;
            observation.glyph_cell_height = height;
        }
        observation.glyph_last_cell_y = y;
        if let Some(metadata) = terminal_glyph_metadata {
            observation.metadata_consumed |=
                !metadata.id.is_empty() && metadata.id.as_str() != "0" && metadata.fallback >= 0;
        }
    }
}

fn draw_console_view_line<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    x: f32,
    y: f32,
    width: f32,
    color: Color,
) {
    let mut canvas = renderer.canvas.borrow_mut();
    let mut path = femtovg::Path::new();
    path.move_to(x, y);
    path.line_to(x + width, y);
    canvas.stroke_path(
        &path,
        &femtovg::Paint::color(to_femtovg_color(&color))
            .with_line_width((renderer.scale_factor.get() / 2.).max(1.)),
    );
}

fn draw_console_view_line_logical<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    x: f32,
    y: f32,
    width: f32,
    color: Color,
) {
    let scale = renderer.scale_factor.get();
    draw_console_view_line(renderer, x * scale, y * scale, width * scale, color);
}

fn draw_console_view_cursor_rect<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    shape: i32,
    color: Color,
) {
    if shape == 3 {
        return;
    }
    let mut canvas = renderer.canvas.borrow_mut();
    let mut path = femtovg::Path::new();
    let cursor_x = x.floor() + 0.5;
    let cursor_y = y.floor() + 0.5;
    let cursor_width = (width.floor() - 1.).max(1.);
    let cursor_height = (height.floor() - 1.).max(1.);
    match shape {
        0 => path.rect(x.floor(), y.floor(), width.max(1.), height.max(1.)),
        1 => path.rect(x.floor(), (y + height - 2.).floor(), width.max(1.), 1.),
        2 => path.rect(x.floor(), y.floor(), 1., height.max(1.)),
        _ => {
            path.rect(cursor_x, cursor_y, cursor_width, cursor_height);
        }
    }
    canvas.fill_path(&path, &femtovg::Paint::color(to_femtovg_color(&color)));
}

fn draw_console_view_cursor_rect_logical<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    shape: i32,
    color: Color,
) {
    let scale = renderer.scale_factor.get();
    draw_console_view_cursor_rect(
        renderer,
        x * scale,
        y * scale,
        width * scale,
        height * scale,
        shape,
        color,
    );
}

fn draw_console_view_batches<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    item_rc: &ItemRc,
    font_request: FontRequest,
    _geometry: PhysicalRect,
    commands: Vec<ConsoleViewBatchCommand>,
) -> ConsoleViewGlyphRunObservation {
    let before_font_cache = font_cache::FONT_CACHE.with(|cache| cache.borrow().stats());
    let before_atlas = renderer.canvas.borrow().glyph_atlas_stats();
    let mut glyph_run_observation = ConsoleViewGlyphRunObservation::default();
    for command in commands {
        match &command {
            ConsoleViewBatchCommand::FillSelection { y, height, .. } => {
                if glyph_run_observation.selection_cell_height <= 0. {
                    glyph_run_observation.selection_cell_y = *y;
                    glyph_run_observation.selection_cell_height = *height;
                }
                glyph_run_observation.selection_last_cell_y = *y;
            }
            ConsoleViewBatchCommand::DrawCursor { y, height, .. } => {
                if glyph_run_observation.cursor_cell_height <= 0. {
                    glyph_run_observation.cursor_cell_y = *y;
                    glyph_run_observation.cursor_cell_height = *height;
                }
                glyph_run_observation.cursor_last_cell_y = *y;
            }
            _ => {}
        }
        draw_console_view_batch_command(
            renderer,
            item_rc,
            font_request.clone(),
            command,
            &mut glyph_run_observation,
        );
    }
    let after_atlas = renderer.canvas.borrow().glyph_atlas_stats();
    let after_font_cache = font_cache::FONT_CACHE.with(|cache| cache.borrow().stats());
    glyph_run_observation.atlas_texture_count = after_atlas.texture_count as i32;
    glyph_run_observation.atlas_rendered_glyph_count = after_atlas.rendered_glyph_count as i32;
    glyph_run_observation.atlas_upload_count = after_atlas.upload_count as i32;
    glyph_run_observation.atlas_texture_alloc_count = after_atlas.texture_alloc_count as i32;
    glyph_run_observation.atlas_generation = after_atlas.generation as i32;
    glyph_run_observation.atlas_rebuild_count = after_atlas.clear_count as i32;
    glyph_run_observation.atlas_instance_present = after_atlas.texture_count > 0
        || after_atlas.rendered_glyph_count > 0
        || after_atlas.upload_count > before_atlas.upload_count
        || after_atlas.texture_alloc_count > before_atlas.texture_alloc_count;
    glyph_run_observation.font_cache_lookup_delta =
        after_font_cache.lookup_count.saturating_sub(before_font_cache.lookup_count) as i32;
    glyph_run_observation.font_cache_insert_delta =
        after_font_cache.insert_count.saturating_sub(before_font_cache.insert_count) as i32;
    glyph_run_observation.font_cache_font_count = after_font_cache.cached_font_count as i32;
    glyph_run_observation.text_context_observed = after_font_cache.text_context_observed;
    glyph_run_observation
}

fn console_view_terminal_glyph_metadata_count(commands: &[ConsoleViewBatchCommand]) -> i32 {
    commands
        .iter()
        .filter(|command| {
            matches!(
                command,
                ConsoleViewBatchCommand::DrawText {
                    terminal_glyph_id,
                    terminal_glyph_fallback,
                    ..
                } if !terminal_glyph_id.is_empty()
                    && terminal_glyph_id.as_str() != "0"
                    && *terminal_glyph_fallback >= 0
            )
        })
        .count() as i32
}

fn draw_console_view_batch_command<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    _item_rc: &ItemRc,
    font_request: FontRequest,
    command: ConsoleViewBatchCommand,
    glyph_run_observation: &mut ConsoleViewGlyphRunObservation,
) {
    match command {
        ConsoleViewBatchCommand::FillRect { x, y, width, height, color } => {
            draw_console_view_rect_logical(renderer, x, y, width, height, color);
        }
        ConsoleViewBatchCommand::FillSelection { x, y, width, height, color } => {
            draw_console_view_rect_logical(renderer, x, y, width, height, color);
        }
        ConsoleViewBatchCommand::DrawText {
            x,
            y,
            width,
            height,
            text,
            color,
            terminal_glyph_id,
            terminal_glyph_fallback,
        } => {
            let terminal_glyph_metadata =
                TerminalGlyphMetadata { id: terminal_glyph_id, fallback: terminal_glyph_fallback };
            draw_console_view_text_rect(
                renderer,
                font_request,
                x,
                y,
                width,
                height,
                text,
                color,
                Some(&terminal_glyph_metadata),
                Some(glyph_run_observation),
            );
        }
        ConsoleViewBatchCommand::DrawLine { x, y, width, color } => {
            draw_console_view_line_logical(renderer, x, y, width, color);
        }
        ConsoleViewBatchCommand::DrawCursor { x, y, width, height, color, shape } => {
            draw_console_view_cursor_rect_logical(renderer, x, y, width, height, shape, color);
        }
        ConsoleViewBatchCommand::ScrollViewport => {}
    }
}

fn draw_console_view_cursor<R: femtovg::Renderer + TextureImporter>(
    renderer: &mut GLItemRenderer<'_, R>,
    col: usize,
    row: usize,
    width_cols: usize,
    shape: i32,
    cell_width: f32,
    cell_height: f32,
    color: Color,
) {
    if shape == 3 {
        return;
    }
    let mut canvas = renderer.canvas.borrow_mut();
    let mut path = femtovg::Path::new();
    let x = col as f32 * cell_width;
    let y = row as f32 * cell_height;
    let width = width_cols as f32 * cell_width;
    let cursor_x = x.floor() + 0.5;
    let cursor_y = y.floor() + 0.5;
    let cursor_width = (width.floor() - 1.).max(1.);
    let cursor_height = (cell_height.floor() - 1.).max(1.);
    match shape {
        0 => path.rect(x.floor(), y.floor(), width.max(1.), cell_height.max(1.)),
        1 => path.rect(x.floor(), (y + cell_height - 2.).floor(), width.max(1.), 1.),
        2 => path.rect(x.floor(), y.floor(), 1., cell_height.max(1.)),
        _ => {
            path.rect(cursor_x, cursor_y, cursor_width, cursor_height);
        }
    }
    canvas.fill_path(&path, &femtovg::Paint::color(to_femtovg_color(&color)));
}

pub use femtovg::Canvas;
pub type CanvasRc<R> = Rc<RefCell<Canvas<R>>>;

pub enum ItemGraphicsCacheEntry<R: femtovg::Renderer + TextureImporter> {
    Texture(Rc<Texture<R>>),
    TextureWithOrigin {
        texture: Rc<Texture<R>>,
        /// Designated point where to draw the texture, relative to the item this cache entry is associated with.
        origin: PhysicalPoint,
    },
    ColorizedImage {
        // This original image Rc is kept here to keep the image in the shared image cache, so that
        // changes to the colorization brush will not require re-uploading the image.
        _original_image: Rc<Texture<R>>,
        colorized_image: Rc<Texture<R>>,
    },
}

impl<R: femtovg::Renderer + TextureImporter> Clone for ItemGraphicsCacheEntry<R> {
    fn clone(&self) -> Self {
        match self {
            Self::Texture(arg0) => Self::Texture(arg0.clone()),
            Self::TextureWithOrigin { texture, origin } => {
                Self::TextureWithOrigin { texture: texture.clone(), origin: *origin }
            }
            Self::ColorizedImage { _original_image, colorized_image } => Self::ColorizedImage {
                _original_image: _original_image.clone(),
                colorized_image: colorized_image.clone(),
            },
        }
    }
}

impl<R: femtovg::Renderer + TextureImporter> ItemGraphicsCacheEntry<R> {
    fn as_texture(&self) -> &Rc<Texture<R>> {
        match self {
            ItemGraphicsCacheEntry::Texture(image) => image,
            ItemGraphicsCacheEntry::TextureWithOrigin { texture, .. } => texture,
            ItemGraphicsCacheEntry::ColorizedImage { colorized_image, .. } => colorized_image,
        }
    }
    fn is_colorized_image(&self) -> bool {
        matches!(self, ItemGraphicsCacheEntry::ColorizedImage { .. })
    }
}

pub(super) type ItemGraphicsCache<R> = ItemCache<Option<ItemGraphicsCacheEntry<R>>>;

const KAPPA90: f32 = 0.55228;

#[derive(Clone)]
struct State {
    scissor: LogicalRect,
    global_alpha: f32,
    current_render_target: femtovg::RenderTarget,
}

pub struct GLItemRenderer<'a, R: femtovg::Renderer + TextureImporter> {
    graphics_cache: &'a ItemGraphicsCache<R>,
    texture_cache: &'a RefCell<super::images::TextureCache<R>>,
    box_shadow_cache: FemtovgBoxShadowCache<R>,
    canvas: CanvasRc<R>,
    // Textures from layering or tiling that were scheduled for rendering where we can't delete the femtovg::ImageId yet
    // because that can only happen after calling `flush`. Otherwise femtovg ends up processing
    // `set_render_target` commands with image ids that have been deleted.
    textures_to_delete_after_flush: RefCell<Vec<Rc<super::images::Texture<R>>>>,
    window: &'a i_slint_core::api::Window,
    scale_factor: ScaleFactor,
    text_layout_cache: &'a sharedparley::TextLayoutCache,
    /// track the state manually since femtovg don't have accessor for its state
    state: Vec<State>,
    metrics: RenderingMetrics,
}

fn rect_with_radius_to_path(
    rect: PhysicalRect,
    border_radius: PhysicalBorderRadius,
) -> femtovg::Path {
    let mut path = femtovg::Path::new();
    let x = rect.origin.x;
    let y = rect.origin.y;
    let width = rect.size.width;
    let height = rect.size.height;
    if let Some(border_radius) = border_radius.as_uniform() {
        // If we're drawing a circle, use directly connected bezier curves instead of
        // ones with intermediate LineTo verbs, as `rounded_rect` creates, to avoid
        // rendering artifacts due to those edges.
        if width.approx_eq(&height) && (border_radius * 2.).approx_eq(&width) {
            path.circle(x + border_radius, y + border_radius, border_radius);
        } else {
            path.rounded_rect(x, y, width, height, border_radius);
        }
    } else {
        path.rounded_rect_varying(
            x,
            y,
            width,
            height,
            border_radius.top_left,
            border_radius.top_right,
            border_radius.bottom_right,
            border_radius.bottom_left,
        );
    }
    path
}

fn rect_to_path(r: PhysicalRect) -> femtovg::Path {
    rect_with_radius_to_path(r, PhysicalBorderRadius::default())
}

fn adjust_rect_and_border_for_inner_drawing(
    rect: &mut PhysicalRect,
    border_width: &mut PhysicalLength,
) {
    // If the border width exceeds the width, just fill the rectangle.
    *border_width = border_width.min(rect.width_length() / 2.);
    // adjust the size so that the border is drawn within the geometry

    rect.origin += PhysicalSize::from_lengths(*border_width / 2., *border_width / 2.);
    rect.size -= PhysicalSize::from_lengths(*border_width, *border_width);
}

fn path_bounding_box<R: femtovg::Renderer>(
    canvas: &CanvasRc<R>,
    path: &femtovg::Path,
) -> euclid::default::Box2D<f32> {
    // `canvas.path_bbox()` applies the current transform. However we're not interested in that, since
    // we operate in item local coordinates with the `path` parameter as well as the resulting
    // paint.
    let mut canvas = canvas.borrow_mut();
    canvas.save();
    canvas.reset_transform();
    let bounding_box = canvas.path_bbox(path);
    canvas.restore();
    euclid::default::Box2D::new(
        [bounding_box.minx, bounding_box.miny].into(),
        [bounding_box.maxx, bounding_box.maxy].into(),
    )
}

// Return a femtovg::Path (in physical pixels) that represents the clip_rect, radius and border_width (all logical!)
fn clip_path_for_rect_alike_item(
    clip_rect: LogicalRect,
    mut radius: LogicalBorderRadius,
    mut border_width: LogicalLength,
    scale_factor: ScaleFactor,
) -> femtovg::Path {
    // Femtovg renders evenly 50% inside and 50% outside of the border width. The
    // adjust_rect_and_border_for_inner_drawing adjusts the rect so that for drawing it
    // would be entirely an *inner* border. However for clipping we want the rect that's
    // entirely inside, hence the doubling of the width and consequently radius adjustment.
    radius -= LogicalBorderRadius::new_uniform(border_width.get() * KAPPA90);
    border_width *= 2.;

    // Convert from logical to physical pixels
    let mut border_width = border_width * scale_factor;
    let radius = radius * scale_factor;
    let mut clip_rect = clip_rect * scale_factor;

    adjust_rect_and_border_for_inner_drawing(&mut clip_rect, &mut border_width);

    rect_with_radius_to_path(clip_rect, radius)
}

impl<'a, R: femtovg::Renderer + TextureImporter> GLItemRenderer<'a, R> {
    pub fn global_alpha_transparent(&self) -> bool {
        self.state.last().unwrap().global_alpha == 0.0
    }

    pub fn metrics(&self) -> RenderingMetrics {
        self.metrics.clone()
    }
}

impl<'a, R: femtovg::Renderer + TextureImporter> ItemRenderer for GLItemRenderer<'a, R> {
    fn draw_rectangle(
        &mut self,
        rect: Pin<&dyn RenderRectangle>,
        _item_rc: &ItemRc,
        size: LogicalSize,
        _cache: &CachedRenderingData,
    ) {
        let geometry = PhysicalRect::from(size * self.scale_factor);
        if geometry.is_empty() {
            return;
        }
        if self.global_alpha_transparent() {
            return;
        }
        // TODO: cache path in item to avoid re-tesselation
        let path = rect_to_path(geometry);
        let paint = match self.brush_to_paint(rect.background(), &path) {
            Some(paint) => paint,
            None => return,
        }
        // Since we're filling a straight rectangle with either color or gradient, save
        // the extra stroke triangle strip around the edges
        .with_anti_alias(false);
        self.canvas.borrow_mut().fill_path(&path, &paint);
    }

    fn draw_border_rectangle(
        &mut self,
        rect: Pin<&dyn RenderBorderRectangle>,
        _: &ItemRc,
        size: LogicalSize,
        _: &CachedRenderingData,
    ) {
        let mut geometry = PhysicalRect::from(size * self.scale_factor);
        if geometry.is_empty() {
            return;
        }
        if self.global_alpha_transparent() {
            return;
        }

        let border_color = rect.border_color();
        let opaque_border = border_color.is_opaque();
        let mut border_width = if border_color.is_transparent() {
            PhysicalLength::new(0.)
        } else {
            rect.border_width() * self.scale_factor
        };

        // Radius of rounded rect if we were to just fill the rectangle, without a border.
        let mut fill_radius = rect.border_radius() * self.scale_factor;

        // FemtoVG's border radius on stroke is in the middle of the border. But we want it to be the radius of the rectangle itself.
        // This is incorrect if fill_radius < border_width/2, but this can't be fixed. Better to have a radius a bit too big than no radius at all
        fill_radius = fill_radius.outer(border_width / 2. + PhysicalLength::new(1.));
        let stroke_border_radius = fill_radius.inner(border_width / 2.);

        // In case of a transparent border, we want the background to cover the whole rectangle, which is
        // not how femtovg's stroke works. So fill the background separately in the else branch if the
        // border is not opaque.
        let (mut background_path, mut maybe_border_path) = if opaque_border {
            // In CSS the border is entirely towards the inside of the boundary
            // geometry, while in femtovg the line with for a stroke is 50% in-
            // and 50% outwards. We choose the CSS model, so the inner rectangle
            // is adjusted accordingly.
            adjust_rect_and_border_for_inner_drawing(&mut geometry, &mut border_width);

            (rect_with_radius_to_path(geometry, stroke_border_radius), None)
        } else {
            let background_path = rect_with_radius_to_path(geometry, fill_radius);

            // In CSS the border is entirely towards the inside of the boundary
            // geometry, while in femtovg the line with for a stroke is 50% in-
            // and 50% outwards. We choose the CSS model, so the inner rectangle
            // is adjusted accordingly.
            adjust_rect_and_border_for_inner_drawing(&mut geometry, &mut border_width);

            let border_path = rect_with_radius_to_path(geometry, stroke_border_radius);

            (background_path, Some(border_path))
        };

        let fill_paint = self.brush_to_paint(rect.background(), &background_path);

        let border_paint = self
            .brush_to_paint(
                rect.border_color(),
                maybe_border_path.as_ref().unwrap_or(&background_path),
            )
            .map(|mut paint| {
                paint.set_line_width(border_width.get());
                paint
            });

        let mut canvas = self.canvas.borrow_mut();
        if let Some(paint) = fill_paint {
            canvas.fill_path(&background_path, &paint);
        }
        if let Some(border_paint) = border_paint {
            canvas.stroke_path(
                maybe_border_path.as_mut().unwrap_or(&mut background_path),
                &border_paint,
            );
        }
    }

    fn draw_custom_gpu_item(
        &mut self,
        item: Pin<&items::CustomGpuItem>,
        _: &ItemRc,
        size: LogicalSize,
        _: &CachedRenderingData,
    ) {
        let geometry = PhysicalRect::from(size * self.scale_factor);
        if geometry.is_empty() || self.global_alpha_transparent() {
            return;
        }

        let cell_width = (item.cell_width() * self.scale_factor).get().max(1.);
        let cell_height = (item.cell_height() * self.scale_factor).get().max(1.);
        let mut canvas = self.canvas.borrow_mut();

        let mut background = femtovg::Path::new();
        background.rect(0., 0., geometry.width(), geometry.height());
        canvas.fill_path(&background, &femtovg::Paint::color(to_femtovg_color(&item.background())));

        let grid_paint = femtovg::Paint::color(to_femtovg_color(&item.grid_color()))
            .with_line_width((self.scale_factor.get() / 2.).max(1.));
        let mut grid = femtovg::Path::new();

        let mut x = 0.;
        while x <= geometry.width() {
            grid.move_to(x, 0.);
            grid.line_to(x, geometry.height());
            x += cell_width;
        }

        let mut y = 0.;
        while y <= geometry.height() {
            grid.move_to(0., y);
            grid.line_to(geometry.width(), y);
            y += cell_height;
        }

        canvas.stroke_path(&grid, &grid_paint);
    }

    fn draw_console_view(
        &mut self,
        item: Pin<&items::ConsoleView>,
        item_rc: &ItemRc,
        size: LogicalSize,
        _: &CachedRenderingData,
    ) {
        if std::env::var_os("EASY_AGENT_RENDERER_BACKEND_PANIC_ON_CONSOLEVIEW").is_some()
            && !EASY_AGENT_CONSOLE_VIEW_PANIC_FIRED.swap(true, Ordering::Relaxed)
        {
            panic!("easy-agent fault injection: Slint femtovg ConsoleView paint path panic");
        }

        let geometry = PhysicalRect::from(size * self.scale_factor);
        if geometry.is_empty() || self.global_alpha_transparent() {
            return;
        }

        let cell_width = (item.cell_width() * self.scale_factor).get().max(1.);
        let cell_height = (item.cell_height() * self.scale_factor).get().max(1.);
        let columns = (geometry.width() / cell_width).floor().max(1.) as i32;
        let rows = (geometry.height() / cell_height).floor().max(1.) as i32;
        item.columns.set(columns);
        item.rows.set(rows);

        if let Some(commands) = console_view_batch_commands(item.selection_background(), item) {
            item.draw_command_count.set(commands.len() as i32);
            let terminal_glyph_metadata_count =
                console_view_terminal_glyph_metadata_count(&commands);
            item.terminal_glyph_metadata_count.set(terminal_glyph_metadata_count);
            item.terminal_glyph_metadata_present.set(terminal_glyph_metadata_count > 0);
            let font_request = console_view_font_request(item, item_rc);
            let glyph_run_observation =
                draw_console_view_batches(self, item_rc, font_request, geometry, commands);
            item.terminal_glyph_run_draw_count.set(glyph_run_observation.draw_count);
            item.terminal_glyph_run_glyph_count.set(glyph_run_observation.glyph_count);
            item.terminal_glyph_run_metadata_consumed.set(glyph_run_observation.metadata_consumed);
            item.terminal_glyph_atlas_instance_present
                .set(glyph_run_observation.atlas_instance_present);
            item.terminal_glyph_atlas_generation.set(glyph_run_observation.atlas_generation);
            item.terminal_glyph_atlas_rebuild_count.set(glyph_run_observation.atlas_rebuild_count);
            item.terminal_glyph_atlas_texture_count.set(glyph_run_observation.atlas_texture_count);
            item.terminal_glyph_atlas_rendered_glyph_count
                .set(glyph_run_observation.atlas_rendered_glyph_count);
            item.terminal_glyph_atlas_upload_count.set(glyph_run_observation.atlas_upload_count);
            item.terminal_glyph_atlas_texture_alloc_count
                .set(glyph_run_observation.atlas_texture_alloc_count);
            item.terminal_glyph_font_cache_lookup_delta
                .set(glyph_run_observation.font_cache_lookup_delta);
            item.terminal_glyph_font_cache_insert_delta
                .set(glyph_run_observation.font_cache_insert_delta);
            item.terminal_glyph_font_cache_font_count
                .set(glyph_run_observation.font_cache_font_count);
            item.terminal_glyph_text_context_observed
                .set(glyph_run_observation.text_context_observed);
            item.terminal_glyph_baseline_y.set(glyph_run_observation.glyph_baseline_y);
            item.terminal_glyph_cell_y.set(glyph_run_observation.glyph_cell_y);
            item.terminal_glyph_cell_height.set(glyph_run_observation.glyph_cell_height);
            item.terminal_glyph_last_cell_y.set(glyph_run_observation.glyph_last_cell_y);
            item.terminal_glyph_fixed_cell_advance_enabled
                .set(glyph_run_observation.fixed_cell_advance_enabled);
            item.terminal_glyph_fixed_cell_advance.set(glyph_run_observation.fixed_cell_advance);
            item.terminal_selection_cell_y.set(glyph_run_observation.selection_cell_y);
            item.terminal_selection_cell_height.set(glyph_run_observation.selection_cell_height);
            item.terminal_selection_last_cell_y.set(glyph_run_observation.selection_last_cell_y);
            item.terminal_cursor_cell_y.set(glyph_run_observation.cursor_cell_y);
            item.terminal_cursor_cell_height.set(glyph_run_observation.cursor_cell_height);
            item.terminal_cursor_last_cell_y.set(glyph_run_observation.cursor_last_cell_y);
            return;
        }

        item.terminal_glyph_metadata_count.set(0);
        item.terminal_glyph_metadata_present.set(false);
        item.terminal_glyph_run_draw_count.set(0);
        item.terminal_glyph_run_glyph_count.set(0);
        item.terminal_glyph_run_metadata_consumed.set(false);
        item.terminal_glyph_atlas_instance_present.set(false);
        item.terminal_glyph_atlas_generation.set(0);
        item.terminal_glyph_atlas_rebuild_count.set(0);
        item.terminal_glyph_atlas_texture_count.set(0);
        item.terminal_glyph_atlas_rendered_glyph_count.set(0);
        item.terminal_glyph_atlas_upload_count.set(0);
        item.terminal_glyph_atlas_texture_alloc_count.set(0);
        item.terminal_glyph_font_cache_lookup_delta.set(0);
        item.terminal_glyph_font_cache_insert_delta.set(0);
        item.terminal_glyph_font_cache_font_count.set(0);
        item.terminal_glyph_text_context_observed.set(false);
        item.terminal_glyph_baseline_y.set(0.);
        item.terminal_glyph_cell_y.set(0.);
        item.terminal_glyph_cell_height.set(0.);
        item.terminal_glyph_last_cell_y.set(0.);
        item.terminal_glyph_fixed_cell_advance_enabled.set(false);
        item.terminal_glyph_fixed_cell_advance.set(0.);
        item.terminal_selection_cell_y.set(0.);
        item.terminal_selection_cell_height.set(0.);
        item.terminal_selection_last_cell_y.set(0.);
        item.terminal_cursor_cell_y.set(0.);
        item.terminal_cursor_cell_height.set(0.);
        item.terminal_cursor_last_cell_y.set(0.);

        if let Some(commands) = console_view_structured_commands(
            columns as usize,
            rows as usize,
            cell_width,
            cell_height,
            item.background(),
            item.foreground(),
            item.cursor_color(),
            item,
        ) {
            item.draw_command_count.set(commands.len() as i32);
            for command in commands {
                match command {
                    ConsoleViewStructuredCommand::FillRect { x, y, width, height, color } => {
                        draw_console_view_rect(self, x, y, width, height, color);
                    }
                    ConsoleViewStructuredCommand::DrawCellText { col, row, text, color } => {
                        draw_console_view_text_cell(
                            self, item, item_rc, size, col, row, text, color,
                        );
                    }
                    ConsoleViewStructuredCommand::DrawDecoration {
                        col,
                        row,
                        cols,
                        color,
                        underline,
                    } => {
                        let y = if underline {
                            (row as f32 + 0.86) * cell_height
                        } else {
                            (row as f32 + 0.58) * cell_height
                        };
                        draw_console_view_line(
                            self,
                            col as f32 * cell_width,
                            y,
                            cols as f32 * cell_width,
                            color,
                        );
                    }
                    ConsoleViewStructuredCommand::DrawCursor {
                        col,
                        row,
                        width_cols,
                        color,
                        shape,
                    } => {
                        draw_console_view_cursor(
                            self,
                            col,
                            row,
                            width_cols,
                            shape,
                            cell_width,
                            cell_height,
                            color,
                        );
                    }
                }
            }
            return;
        }

        let commands = console_view_mvp_commands(
            columns as usize,
            rows as usize,
            cell_width,
            cell_height,
            item.background(),
            item.foreground(),
            item.selection_background(),
            item.cursor_color(),
            item.has_focus(),
            item.text(),
            item.key_event_count(),
            item.wheel_event_count(),
        );
        item.draw_command_count.set(commands.len() as i32);

        for command in commands {
            match command {
                ConsoleViewMvpCommand::FillRect { x, y, width, height, color } => {
                    draw_console_view_rect(self, x, y, width, height, color);
                }
                ConsoleViewMvpCommand::DrawTextLine { row, text, color } => {
                    draw_console_view_text_cell(self, item, item_rc, size, 0, row, text, color);
                }
                ConsoleViewMvpCommand::DrawCursor { col, row, color } => {
                    draw_console_view_cursor(self, col, row, 1, 0, cell_width, cell_height, color);
                }
            }
        }
    }

    fn draw_window_background(
        &mut self,
        rect: Pin<&dyn RenderRectangle>,
        _self_rc: &ItemRc,
        _size: LogicalSize,
        _cache: &CachedRenderingData,
    ) {
        // register a dependency for the partial renderer's dirty tracker. The actual rendering is done earlier in SkiaRenderer.
        let _ = rect.background();
    }

    fn draw_image(
        &mut self,
        image: Pin<&dyn RenderImage>,
        item_rc: &ItemRc,
        size: LogicalSize,
        _cache: &CachedRenderingData,
    ) {
        self.draw_image_impl(item_rc, image, size);
    }

    fn draw_text(
        &mut self,
        text: Pin<&dyn RenderText>,
        self_rc: &ItemRc,
        size: LogicalSize,
        _cache: &CachedRenderingData,
    ) {
        if self.global_alpha_transparent() {
            return;
        }

        sharedparley::draw_text(self, text, Some(self_rc), size, Some(self.text_layout_cache));
    }

    fn draw_text_input(
        &mut self,
        text_input: Pin<&items::TextInput>,
        self_rc: &ItemRc,
        size: LogicalSize,
    ) {
        if self.global_alpha_transparent() {
            return;
        }

        sharedparley::draw_text_input(self, text_input, self_rc, size, None);
    }

    fn draw_path(&mut self, path: Pin<&items::Path>, item_rc: &ItemRc, _size: LogicalSize) {
        if self.global_alpha_transparent() {
            return;
        }

        let (offset, path_events) = match path.fitted_path_events(item_rc) {
            Some(offset_and_events) => offset_and_events,
            None => return,
        };

        let mut femtovg_path = femtovg::Path::new();

        /// Contrary to the SVG spec, femtovg does not use the orientation of the path to
        /// know if it needs to fill or not some part, it uses its own Solidity enum.
        /// We must then compute ourself the orientation and set the Solidity accordingly.
        #[derive(Default)]
        struct OrientationCalculator {
            area: f32,
            prev: Point,
        }

        impl OrientationCalculator {
            fn add_point(&mut self, p: Point) {
                self.area += (p.x - self.prev.x) * (p.y + self.prev.y);
                self.prev = p;
            }
        }

        use femtovg::Solidity;

        let mut orient = OrientationCalculator::default();

        for x in path_events.iter() {
            match x {
                lyon_path::Event::Begin { at } => {
                    femtovg_path.solidity(if orient.area < 0. {
                        Solidity::Hole
                    } else {
                        Solidity::Solid
                    });
                    femtovg_path
                        .move_to(at.x * self.scale_factor.get(), at.y * self.scale_factor.get());
                    orient.area = 0.;
                    orient.prev = at;
                }
                lyon_path::Event::Line { from: _, to } => {
                    femtovg_path
                        .line_to(to.x * self.scale_factor.get(), to.y * self.scale_factor.get());
                    orient.add_point(to);
                }
                lyon_path::Event::Quadratic { from: _, ctrl, to } => {
                    femtovg_path.quad_to(
                        ctrl.x * self.scale_factor.get(),
                        ctrl.y * self.scale_factor.get(),
                        to.x * self.scale_factor.get(),
                        to.y * self.scale_factor.get(),
                    );
                    orient.add_point(to);
                }

                lyon_path::Event::Cubic { from: _, ctrl1, ctrl2, to } => {
                    femtovg_path.bezier_to(
                        ctrl1.x * self.scale_factor.get(),
                        ctrl1.y * self.scale_factor.get(),
                        ctrl2.x * self.scale_factor.get(),
                        ctrl2.y * self.scale_factor.get(),
                        to.x * self.scale_factor.get(),
                        to.y * self.scale_factor.get(),
                    );
                    orient.add_point(to);
                }
                lyon_path::Event::End { last: _, first: _, close } => {
                    femtovg_path.solidity(if orient.area < 0. {
                        Solidity::Hole
                    } else {
                        Solidity::Solid
                    });
                    if close {
                        femtovg_path.close()
                    }
                }
            }
        }

        let anti_alias = path.anti_alias();

        let fill_paint = self.brush_to_paint(path.fill(), &femtovg_path).map(|mut fill_paint| {
            fill_paint.set_fill_rule(match path.fill_rule() {
                FillRule::Evenodd => femtovg::FillRule::EvenOdd,
                FillRule::Nonzero | _ => femtovg::FillRule::NonZero,
            });
            fill_paint.set_anti_alias(anti_alias);
            fill_paint
        });

        let border_paint = self.brush_to_paint(path.stroke(), &femtovg_path).map(|mut paint| {
            paint.set_line_width((path.stroke_width() * self.scale_factor).get());
            paint.set_line_cap(match path.stroke_line_cap() {
                items::LineCap::Round => femtovg::LineCap::Round,
                items::LineCap::Square => femtovg::LineCap::Square,
                items::LineCap::Butt | _ => femtovg::LineCap::Butt,
            });
            paint.set_line_join(match path.stroke_line_join() {
                items::LineJoin::Round => femtovg::LineJoin::Round,
                items::LineJoin::Bevel => femtovg::LineJoin::Bevel,
                items::LineJoin::Miter | _ => femtovg::LineJoin::Miter,
            });
            paint.set_miter_limit(path.stroke_miter_limit());
            paint.set_anti_alias(anti_alias);
            paint
        });

        self.canvas.borrow_mut().save_with(|canvas| {
            canvas.translate(offset.x, offset.y);
            if let Some(fill_paint) = &fill_paint {
                canvas.fill_path(&femtovg_path, fill_paint);
            }
            if let Some(border_paint) = &border_paint {
                canvas.stroke_path(&femtovg_path, border_paint);
            }
        })
    }

    /// Draws a rectangular shadow shape, which is usually placed underneath another rectangular shape
    /// with an offset (the drop-shadow-offset-x/y). The algorithm follows the HTML Canvas spec 4.12.5.1.18:
    ///  * Create a new image to cache the shadow rendering
    ///  * Fill the image with transparent "black"
    ///  * Draw the (rounded) rectangle at shadow offset_x/offset_y
    ///  * Blur the image
    ///  * Fill the image with the shadow color and SourceIn as composition mode
    ///  * Draw the shadow image
    fn draw_box_shadow(
        &mut self,
        box_shadow: Pin<&items::BoxShadow>,
        item_rc: &ItemRc,
        _size: LogicalSize,
    ) {
        if box_shadow.color().alpha() == 0
            || (box_shadow.blur() == LogicalLength::zero()
                && box_shadow.offset_x() == LogicalLength::zero()
                && box_shadow.offset_y() == LogicalLength::zero())
        {
            return;
        }

        let cache_entry = self.box_shadow_cache.get_box_shadow(
            item_rc,
            self.graphics_cache,
            box_shadow,
            self.scale_factor,
            |shadow_options| {
                let blur = shadow_options.blur;
                let width = shadow_options.width;
                let height = shadow_options.height;
                let radius = shadow_options.radius;

                let shadow_rect = PhysicalRect::new(
                    PhysicalPoint::default(),
                    PhysicalSize::from_lengths(width + blur * 2., height + blur * 2.),
                );

                let shadow_image_width = shadow_rect.width().ceil() as u32;
                let shadow_image_height = shadow_rect.height().ceil() as u32;

                let shadow_image = Texture::new_empty_on_gpu(
                    &self.canvas,
                    shadow_image_width,
                    shadow_image_height,
                )?;

                {
                    let mut canvas = self.canvas.borrow_mut();
                    canvas.save();

                    canvas.set_render_target(shadow_image.as_render_target());

                    canvas.reset();

                    canvas.clear_rect(
                        0,
                        0,
                        shadow_rect.width().ceil() as u32,
                        shadow_rect.height().ceil() as u32,
                        femtovg::Color::rgba(0, 0, 0, 0),
                    );

                    let mut shadow_path = femtovg::Path::new();
                    shadow_path.rounded_rect(
                        blur.get(),
                        blur.get(),
                        width.get(),
                        height.get(),
                        radius.get(),
                    );
                    canvas.fill_path(
                        &shadow_path,
                        &femtovg::Paint::color(femtovg::Color::rgb(255, 255, 255)),
                    );
                }

                let shadow_image = if blur.get() > 0. {
                    let blurred_image = shadow_image
                        .filter(femtovg::ImageFilter::GaussianBlur { sigma: blur.get() / 2. });

                    self.canvas.borrow_mut().set_render_target(blurred_image.as_render_target());

                    self.textures_to_delete_after_flush.borrow_mut().push(shadow_image);

                    blurred_image
                } else {
                    shadow_image
                };

                {
                    let mut canvas = self.canvas.borrow_mut();

                    canvas.global_composite_operation(femtovg::CompositeOperation::SourceIn);

                    let mut shadow_image_rect = femtovg::Path::new();
                    shadow_image_rect.rect(0., 0., shadow_rect.width(), shadow_rect.height());
                    canvas.fill_path(
                        &shadow_image_rect,
                        &femtovg::Paint::color(to_femtovg_color(&box_shadow.color())),
                    );

                    canvas.restore();

                    canvas.set_render_target(self.current_render_target());
                }

                Some(ItemGraphicsCacheEntry::Texture(shadow_image))
            },
        );

        let shadow_image = match &cache_entry {
            Some(cached_shadow_image) => cached_shadow_image.as_texture(),
            None => return, // Zero width or height shadow
        };

        let shadow_image_size = match shadow_image.size() {
            Some(size) => size,
            None => return,
        };

        // On the paint for the box shadow, we don't need anti-aliasing on the fringes,
        // since we are just blitting a texture. This saves a triangle strip for the stroke.
        let shadow_image_paint = shadow_image.as_paint().with_anti_alias(false);

        let mut shadow_image_rect = femtovg::Path::new();
        shadow_image_rect.rect(
            0.,
            0.,
            shadow_image_size.width as f32,
            shadow_image_size.height as f32,
        );

        self.canvas.borrow_mut().save_with(|canvas| {
            let blur = box_shadow.blur() * self.scale_factor;
            let offset = LogicalPoint::from_lengths(box_shadow.offset_x(), box_shadow.offset_y())
                * self.scale_factor;
            canvas.translate(offset.x - blur.get(), offset.y - blur.get());
            canvas.fill_path(&shadow_image_rect, &shadow_image_paint);
        });
    }

    fn visit_opacity(
        &mut self,
        opacity_item: Pin<&Opacity>,
        item_rc: &ItemRc,
        _size: LogicalSize,
    ) -> RenderingResult {
        let opacity = opacity_item.opacity();
        if Opacity::need_layer(item_rc, opacity) {
            self.render_and_blend_layer(opacity, item_rc)
        } else {
            self.apply_opacity(opacity);
            self.graphics_cache.release(item_rc);
            RenderingResult::ContinueRenderingChildren
        }
    }

    fn visit_layer(
        &mut self,
        layer_item: Pin<&Layer>,
        self_rc: &ItemRc,
        _size: LogicalSize,
    ) -> RenderingResult {
        if layer_item.cache_rendering_hint() {
            self.render_and_blend_layer(1.0, self_rc)
        } else {
            self.graphics_cache.release(self_rc);
            RenderingResult::ContinueRenderingChildren
        }
    }

    fn visit_clip(
        &mut self,
        clip_item: Pin<&Clip>,
        item_rc: &ItemRc,
        size: LogicalSize,
    ) -> RenderingResult {
        if !clip_item.clip() {
            return RenderingResult::ContinueRenderingChildren;
        }

        // Note: This is correct, combine_clip and get_current_clip operate on logical coordinates.
        let geometry = LogicalRect::from(size);

        // If clipping is enabled but the clip element is outside the visible range, then we don't
        // need to bother doing anything, not even rendering the children.
        if !self.get_current_clip().intersects(&geometry) {
            return RenderingResult::ContinueRenderingWithoutChildren;
        }

        let radius = clip_item.logical_border_radius();
        let border_width = clip_item.border_width();

        if !radius.is_zero() {
            if let Some((layer_origin, layer_image)) =
                self.render_layer(item_rc, &|| item_rc.geometry())
            {
                let layer_image_paint = layer_image.as_paint();

                let layer_path = clip_path_for_rect_alike_item(
                    geometry,
                    radius,
                    border_width,
                    self.scale_factor,
                );

                self.canvas.borrow_mut().save_with(|canvas| {
                    canvas.translate(layer_origin.x, layer_origin.y);
                    canvas.fill_path(&layer_path, &layer_image_paint);
                });
            }

            RenderingResult::ContinueRenderingWithoutChildren
        } else {
            self.graphics_cache.release(item_rc);
            self.combine_clip(geometry, radius, border_width);
            RenderingResult::ContinueRenderingChildren
        }
    }

    fn combine_clip(
        &mut self,
        clip_rect: LogicalRect,
        radius: LogicalBorderRadius,
        border_width: LogicalLength,
    ) -> bool {
        let clip = &mut self.state.last_mut().unwrap().scissor;
        let clip_region_valid = match clip.intersection(&clip_rect) {
            Some(r) => {
                *clip = r;
                true
            }
            None => {
                *clip = LogicalRect::default();
                false
            }
        };

        let clip_path =
            clip_path_for_rect_alike_item(clip_rect, radius, border_width, self.scale_factor);

        let clip_path_bounds = path_bounding_box(&self.canvas, &clip_path);

        self.canvas.borrow_mut().intersect_scissor(
            clip_path_bounds.min.x,
            clip_path_bounds.min.y,
            clip_path_bounds.width(),
            clip_path_bounds.height(),
        );

        // femtovg only supports rectangular clipping. Non-rectangular clips must be handled via `apply_clip`,
        // which can render children into a layer.
        debug_assert!(radius.is_zero());

        clip_region_valid
    }

    fn get_current_clip(&self) -> LogicalRect {
        self.state.last().unwrap().scissor
    }

    fn save_state(&mut self) {
        self.canvas.borrow_mut().save();
        self.state.push(self.state.last().unwrap().clone());
    }

    fn restore_state(&mut self) {
        self.state.pop();
        self.canvas.borrow_mut().restore();
    }

    fn scale_factor(&self) -> f32 {
        self.scale_factor.get()
    }

    fn draw_cached_pixmap(
        &mut self,
        item_rc: &ItemRc,
        update_fn: &dyn Fn(&mut dyn FnMut(u32, u32, &[u8])),
    ) {
        let canvas = &self.canvas;

        let cache_entry = self.graphics_cache.get_or_update_cache_entry(item_rc, || {
            let mut cached_image = None;
            update_fn(&mut |width: u32, height: u32, data: &[u8]| {
                use rgb::FromSlice;
                let img = imgref::Img::new(data.as_rgba(), width as usize, height as usize);
                if let Ok(image_id) =
                    canvas.borrow_mut().create_image(img, femtovg::ImageFlags::PREMULTIPLIED)
                {
                    cached_image =
                        Some(ItemGraphicsCacheEntry::Texture(Texture::adopt(canvas, image_id)))
                };
            });
            cached_image
        });
        let image_id = match cache_entry {
            Some(ItemGraphicsCacheEntry::Texture(texture)) => texture.id,
            Some(ItemGraphicsCacheEntry::TextureWithOrigin { texture, .. }) => texture.id,
            Some(ItemGraphicsCacheEntry::ColorizedImage { .. }) => unreachable!(),
            None => return,
        };
        let mut canvas = self.canvas.borrow_mut();

        let image_info = canvas.image_info(image_id).unwrap();
        let (width, height) = (image_info.width() as f32, image_info.height() as f32);
        let fill_paint = femtovg::Paint::image(image_id, 0., 0., width, height, 0.0, 1.0);
        let mut path = femtovg::Path::new();
        path.rect(0., 0., width, height);
        canvas.fill_path(&path, &fill_paint);
    }

    fn draw_string(&mut self, string: &str, color: Color) {
        sharedparley::draw_text(
            self,
            std::pin::pin!((SharedString::from(string), Brush::from(color))),
            None,
            logical_size_from_api(self.window.size().to_logical(self.scale_factor())),
            None,
        );
    }

    fn draw_image_direct(&mut self, image: i_slint_core::graphics::Image) {
        let image_size = image.size();
        let target_width = LogicalLength::new(image_size.width as _);
        let target_height = LogicalLength::new(image_size.height as _);

        let target_w = target_width * self.scale_factor;
        let target_h = target_height * self.scale_factor;

        if target_w.get() <= 0. || target_h.get() <= 0. {
            return;
        }

        let image_inner: &ImageInner = (&image).into();

        let Some(cached_image) =
            TextureCacheKey::new(image_inner, None, Default::default(), Default::default())
                .and_then(|cache_key| {
                    self.texture_cache.borrow_mut().lookup_image_in_cache_or_create(
                        cache_key,
                        || {
                            Texture::new_from_image(
                                image_inner,
                                &self.canvas,
                                None,
                                Default::default(),
                                Default::default(),
                            )
                        },
                    )
                })
                .or_else(|| {
                    Texture::new_from_image(
                        image_inner,
                        &self.canvas,
                        None,
                        Default::default(),
                        Default::default(),
                    )
                })
        else {
            return;
        };

        let image_id = cached_image.id;
        let image_size = cached_image.size().unwrap_or_default().cast();

        let (source_width, source_height) = (image_size.width, image_size.height);

        let fill_paint =
            femtovg::Paint::image(image_id, 0., 0., image_size.width, image_size.height, 0.0, 1.0)
                // We preserve the rectangular shape of the image, so there's no need to apply anti-aliasing
                // at the edges
                .with_anti_alias(false);

        let mut path = femtovg::Path::new();
        path.rect(0., 0., source_width, source_height);

        self.canvas.borrow_mut().save_with(|canvas| {
            canvas.fill_path(&path, &fill_paint);
        })
    }

    fn window(&self) -> &i_slint_core::window::WindowInner {
        i_slint_core::window::WindowInner::from_pub(self.window)
    }

    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }

    fn translate(&mut self, distance: LogicalVector) {
        let physical_distance = distance * self.scale_factor;
        self.canvas.borrow_mut().translate(physical_distance.x, physical_distance.y);
        let clip = &mut self.state.last_mut().unwrap().scissor;
        *clip = clip.translate(-distance)
    }

    fn rotate(&mut self, angle_in_degrees: f32) {
        let angle_in_radians = angle_in_degrees.to_radians();
        self.canvas.borrow_mut().rotate(angle_in_radians);
        let clip = &mut self.state.last_mut().unwrap().scissor;
        // Compute the bounding box of the rotated rectangle
        let (sin, cos) = (-angle_in_radians).sin_cos();
        let rotate_point = |p: LogicalPoint| (p.x * cos - p.y * sin, p.x * sin + p.y * cos);
        let corners = [
            rotate_point(clip.origin),
            rotate_point(clip.origin + euclid::vec2(clip.width(), 0.)),
            rotate_point(clip.origin + euclid::vec2(0., clip.height())),
            rotate_point(clip.origin + clip.size),
        ];
        let origin: LogicalPoint = (
            corners.iter().fold(f32::MAX, |a, b| b.0.min(a)),
            corners.iter().fold(f32::MAX, |a, b| b.1.min(a)),
        )
            .into();
        let end: LogicalPoint = (
            corners.iter().fold(f32::MIN, |a, b| b.0.max(a)),
            corners.iter().fold(f32::MIN, |a, b| b.1.max(a)),
        )
            .into();
        *clip = LogicalRect::new(origin, (end - origin).into());
    }

    fn scale(&mut self, x_factor: f32, y_factor: f32) {
        self.canvas.borrow_mut().scale(x_factor, y_factor);
        let clip = &mut self.state.last_mut().unwrap().scissor;
        clip.origin.x /= x_factor;
        clip.origin.y /= y_factor;
        clip.size.width /= x_factor;
        clip.size.height /= y_factor;
    }

    fn apply_opacity(&mut self, opacity: f32) {
        let state = &mut self.state.last_mut().unwrap().global_alpha;
        *state *= opacity;
        self.canvas.borrow_mut().set_global_alpha(*state);
    }
}

#[derive(Clone)]
pub enum GlyphBrush {
    Fill(femtovg::Paint),
    Stroke(femtovg::Paint),
}

impl<'a, R: femtovg::Renderer + TextureImporter> GlyphRenderer for GLItemRenderer<'a, R> {
    type PlatformBrush = GlyphBrush;

    fn platform_text_fill_brush(
        &mut self,
        brush: Brush,
        size: LogicalSize,
    ) -> Option<Self::PlatformBrush> {
        let text_path = rect_to_path((size * self.scale_factor).into());
        self.brush_to_paint(brush, &text_path).map(GlyphBrush::Fill)
    }

    fn platform_brush_for_color(
        &mut self,
        color: &i_slint_core::Color,
    ) -> Option<Self::PlatformBrush> {
        if color.alpha() == 0 {
            None
        } else {
            Some(GlyphBrush::Fill(femtovg::Paint::color(to_femtovg_color(color))))
        }
    }

    fn platform_text_stroke_brush(
        &mut self,
        stroke_brush: Brush,
        physical_stroke_width: f32,
        size: LogicalSize,
    ) -> Option<Self::PlatformBrush> {
        let text_path = rect_to_path((size * self.scale_factor).into());
        match self.brush_to_paint(stroke_brush.clone(), &text_path) {
            Some(mut paint) => {
                paint.set_line_width(physical_stroke_width);
                Some(GlyphBrush::Stroke(paint))
            }
            None => None,
        }
    }

    fn draw_glyph_run(
        &mut self,
        font: &parley::FontData,
        font_size: PhysicalLength,
        normalized_coords: &[i16],
        _synthesis: &fontique::Synthesis,
        mut brush: Self::PlatformBrush,
        y_offset: sharedparley::PhysicalLength,
        glyphs_it: &mut dyn Iterator<Item = parley::layout::Glyph>,
    ) {
        let font_id = font_cache::FONT_CACHE.with(|cache| cache.borrow_mut().font(font));
        let fixed_cell_advance = CONSOLE_VIEW_FIXED_CELL_ADVANCE.with(|slot| slot.get());
        if fixed_cell_advance.is_some()
            && !EASY_AGENT_CONSOLE_VIEW_FINAL_FONT_DATA_DIAG_FIRED.swap(true, Ordering::AcqRel)
            && std::env::var_os("EASY_AGENT_CONSOLE_VIEW_FINAL_FONT_DATA_DIAG").is_some()
        {
            let data = font.data.as_ref();
            eprintln!(
                "easy-agent ConsoleView final font data diag: index={} len={} fnv1a64={:016x}",
                font.index,
                data.len(),
                fnv1a64(data)
            );
        }
        let glyphs_it = glyphs_it.enumerate().map(move |(index, glyph)| {
            femtovg::PositionedGlyph {
                x: fixed_cell_advance.map(|advance| index as f32 * advance).unwrap_or(glyph.x),
                y: glyph.y + y_offset.get(),
                glyph_id: glyph.id as u16,
            }
        });

        let mut canvas = self.canvas.borrow_mut();

        // When rendering text, the canvas needs to be aligned to the pixel grid.
        Self::align_canvas_during(&mut *canvas, |canvas| match &mut brush {
            GlyphBrush::Fill(paint) => {
                paint.set_font_size(font_size.get());
                canvas.fill_glyph_run(font_id, normalized_coords, glyphs_it, paint).unwrap();
            }
            GlyphBrush::Stroke(paint) => {
                paint.set_font_size(font_size.get());
                canvas.stroke_glyph_run(font_id, normalized_coords, glyphs_it, paint).unwrap();
            }
        })
    }

    fn fill_rectangle(
        &mut self,
        physical_rect: sharedparley::PhysicalRect,
        brush: Self::PlatformBrush,
    ) {
        let paint = match brush {
            GlyphBrush::Fill(paint) => paint,
            GlyphBrush::Stroke(paint) => paint,
        };

        let mut path = femtovg::Path::new();
        path.rect(
            physical_rect.min_x(),
            physical_rect.min_y(),
            physical_rect.width(),
            physical_rect.height(),
        );

        // When rendering text we align to the pixel grid, so do the same for underlines,
        // selection, etc.
        Self::align_canvas_during(&mut *self.canvas.borrow_mut(), |canvas| {
            canvas.fill_path(&path, &paint)
        });
    }
}

fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

impl<'a, R: femtovg::Renderer + TextureImporter> GLItemRenderer<'a, R> {
    pub(super) fn new(
        canvas: &CanvasRc<R>,
        graphics_cache: &'a ItemGraphicsCache<R>,
        texture_cache: &'a RefCell<super::images::TextureCache<R>>,
        text_layout_cache: &'a sharedparley::TextLayoutCache,
        window: &'a i_slint_core::api::Window,
        width: u32,
        height: u32,
    ) -> Self {
        let scale_factor = ScaleFactor::new(window.scale_factor());
        Self {
            graphics_cache,
            texture_cache,
            box_shadow_cache: Default::default(),
            canvas: canvas.clone(),
            textures_to_delete_after_flush: Default::default(),
            window,
            scale_factor,
            text_layout_cache,
            state: vec![State {
                scissor: LogicalRect::new(
                    LogicalPoint::default(),
                    PhysicalSize::new(width as f32, height as f32) / scale_factor,
                ),
                global_alpha: 1.,
                current_render_target: femtovg::RenderTarget::Screen,
            }],
            metrics: RenderingMetrics { layers_created: Some(0), ..Default::default() },
        }
    }

    // In some cases (e.g. when rendering text), the canvas needs to be aligned to the pixel grid.
    // Otherwise, even with nearest-neighbor scaling, the glyphs can have strange artifacts, as
    // the nearest-neighbor algorithm is unstable if the pixel coordinate is at exactly 0.5px,
    // which is very noticable with text.
    //
    // Note that this will currently only align the canvas if it is not rotated and not scaled.
    fn align_canvas_during<Result>(
        canvas: &mut Canvas<R>,
        fun: impl FnOnce(&mut Canvas<R>) -> Result,
    ) -> Result {
        let original_transform = canvas.transform();
        let [a, b, c, d, x, y] = original_transform.0;

        let is_translate_only =
            a.approx_eq(&1.) && b.approx_eq(&0.) && c.approx_eq(&0.) && d.approx_eq(&1.);
        if !is_translate_only {
            return fun(canvas);
        }

        let floored_transform =
            Transform2D::new(a.round(), b.round(), c.round(), d.round(), x.round(), y.round());
        canvas.reset_transform();
        canvas.set_transform(&floored_transform);

        let result = fun(canvas);

        canvas.reset_transform();
        canvas.set_transform(&original_transform);
        result
    }

    fn render_layer(
        &mut self,
        item_rc: &ItemRc,
        layer_bounding_rect_fn: &dyn Fn() -> LogicalRect,
    ) -> Option<(PhysicalPoint, Rc<Texture<R>>)> {
        let existing_layer_texture =
            self.graphics_cache.with_entry(item_rc, |cache_entry| match cache_entry {
                Some(ItemGraphicsCacheEntry::TextureWithOrigin { texture, .. }) => {
                    Some(texture.clone())
                }
                _ => None,
            });

        let cache_entry = self.graphics_cache.get_or_update_cache_entry(item_rc, || {
            let bounding_rect = layer_bounding_rect_fn();
            let origin = bounding_rect.origin * self.scale_factor;
            let size = (bounding_rect.size * self.scale_factor).ceil().try_cast()?;

            let layer_image = existing_layer_texture
                .and_then(|layer_texture| {
                    // If we have an existing layer texture, there must be only one reference from within
                    // the existing cache entry and one through the `existing_layer_texture` variable.
                    // Then it is safe to render new content into it in this callback and when we return
                    // into `get_or_update_cache_entry` the first ref is dropped.
                    debug_assert_eq!(Rc::strong_count(&layer_texture), 2);
                    if layer_texture.size() == Some(size.to_untyped()) {
                        Some(layer_texture)
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    *self.metrics.layers_created.as_mut().unwrap() += 1;
                    Texture::new_empty_on_gpu(&self.canvas, size.width, size.height)
                })?;

            let previous_render_target = self.current_render_target();

            {
                let mut canvas = self.canvas.borrow_mut();
                canvas.save();

                canvas.set_render_target(layer_image.as_render_target());

                canvas.reset();

                canvas.clear_rect(0, 0, size.width, size.height, femtovg::Color::rgba(0, 0, 0, 0));

                canvas.translate(-origin.x, -origin.y);
            }

            *self.state.last_mut().unwrap() = State {
                scissor: bounding_rect,
                global_alpha: 1.,
                current_render_target: layer_image.as_render_target(),
            };

            let window_adapter = self.window().window_adapter();

            i_slint_core::item_rendering::render_item_children(
                self,
                item_rc.item_tree(),
                item_rc.index() as isize,
                &window_adapter,
            );

            {
                let mut canvas = self.canvas.borrow_mut();
                canvas.restore();

                canvas.set_render_target(previous_render_target);
            }

            Some(ItemGraphicsCacheEntry::TextureWithOrigin { texture: layer_image, origin })
        });

        cache_entry.and_then(|item_cache_entry| match item_cache_entry {
            ItemGraphicsCacheEntry::TextureWithOrigin { texture, origin } => {
                Some((origin, texture.clone()))
            }
            _ => None,
        })
    }

    fn render_and_blend_layer(&mut self, alpha_tint: f32, item_rc: &ItemRc) -> RenderingResult {
        let window_adapter = self.window().window_adapter();
        let current_clip = self.get_current_clip();
        if let Some((layer_origin, layer_image)) = self.render_layer(item_rc, &|| {
            // We don't need to include the size of the "layer" item itself, since it has no content.
            // But intersect with the union of the clip with the geometry to make sure we don't
            // render insanely large surface.
            i_slint_core::properties::evaluate_no_tracking(|| {
                i_slint_core::item_rendering::item_children_bounding_rect(item_rc, &window_adapter)
                    .intersection(&current_clip.union(&item_rc.geometry()))
                    .unwrap_or_default()
            })
        }) && let Some(layer_size) = layer_image.size()
        {
            let mut layer_path = femtovg::Path::new();
            // On the paint for the layer, we don't need anti-aliasing on the fringes,
            // since we are just blitting a texture. This saves a triangle strip for the stroke.
            let layer_image_paint =
                layer_image.as_paint_with_alpha(alpha_tint).with_anti_alias(false);

            self.canvas.borrow_mut().save_with(|canvas| {
                canvas.translate(layer_origin.x, layer_origin.y);
                layer_path.rect(0., 0., layer_size.width as _, layer_size.height as _);
                canvas.fill_path(&layer_path, &layer_image_paint);
            });
        }
        RenderingResult::ContinueRenderingWithoutChildren
    }

    fn colorize_image(
        &self,
        original_cache_entry: ItemGraphicsCacheEntry<R>,
        colorize_brush: Brush,
        scaling: ImageRendering,
        tiling: (ImageTiling, ImageTiling),
    ) -> ItemGraphicsCacheEntry<R> {
        if colorize_brush.is_transparent() {
            return original_cache_entry;
        };
        let original_image = original_cache_entry.as_texture();

        let image_size = match original_image.size() {
            Some(size) => size,
            None => return original_cache_entry,
        };

        let scaling_flags = super::images::base_image_flags(scaling, tiling);

        let image_id = original_image.id;
        let colorized_image = self
            .canvas
            .borrow_mut()
            .create_image_empty(
                image_size.width as usize,
                image_size.height as usize,
                femtovg::PixelFormat::Rgba8,
                femtovg::ImageFlags::PREMULTIPLIED | scaling_flags,
            )
            .expect("internal error allocating temporary texture for image colorization");

        let image_size: Size = image_size.cast();

        let mut image_rect = femtovg::Path::new();
        image_rect.rect(0., 0., image_size.width, image_size.height);

        // We fill the entire image, there is no need to apply anti-aliasing around the edges
        let brush_paint = match self.brush_to_paint(colorize_brush, &image_rect) {
            Some(paint) => paint.with_anti_alias(false),
            None => return original_cache_entry,
        };

        self.canvas.borrow_mut().save_with(|canvas| {
            canvas.reset();
            canvas.scale(1., -1.); // Image are rendered upside down
            canvas.translate(0., -image_size.height);
            canvas.set_render_target(femtovg::RenderTarget::Image(colorized_image));

            canvas.global_composite_operation(femtovg::CompositeOperation::Copy);
            canvas.fill_path(
                &image_rect,
                &femtovg::Paint::image(
                    image_id,
                    0.,
                    0.,
                    image_size.width,
                    image_size.height,
                    0.,
                    1.0,
                ),
            );

            canvas.global_composite_operation(femtovg::CompositeOperation::SourceIn);
            canvas.fill_path(&image_rect, &brush_paint);

            canvas.set_render_target(self.current_render_target());
        });

        ItemGraphicsCacheEntry::ColorizedImage {
            _original_image: original_image.clone(),
            colorized_image: Texture::adopt(&self.canvas, colorized_image),
        }
    }

    fn draw_image_impl(
        &mut self,
        item_rc: &ItemRc,
        item: Pin<&dyn RenderImage>,
        size: LogicalSize,
    ) {
        if size.width <= 0. || size.height <= 0. {
            return;
        }

        let cached_image = loop {
            let image_cache_entry = self.graphics_cache.get_or_update_cache_entry(item_rc, || {
                let image = item.source();
                let image_inner: &ImageInner = (&image).into();
                let tiling = item.tiling();

                let target_size_for_scalable_source = if image_inner.is_svg() {
                    let image_size = image.size().cast::<f32>();
                    if image_size.is_empty() {
                        return None;
                    }
                    let t = item.target_size() * self.scale_factor;
                    let fit = i_slint_core::graphics::fit(
                        item.image_fit(),
                        t,
                        IntRect::from_size(image_size.cast()),
                        self.scale_factor,
                        Default::default(), // We only care about the size, so alignments don't matter
                        tiling,
                    );
                    Some(euclid::size2(
                        (image_size.width * fit.source_to_target_x) as u32,
                        (image_size.height * fit.source_to_target_y) as u32,
                    ))
                } else {
                    None
                };

                let image_rendering = item.rendering();

                TextureCacheKey::new(
                    image_inner,
                    target_size_for_scalable_source,
                    image_rendering,
                    tiling,
                )
                .and_then(|cache_key| {
                    self.texture_cache.borrow_mut().lookup_image_in_cache_or_create(
                        cache_key,
                        || {
                            Texture::new_from_image(
                                image_inner,
                                &self.canvas,
                                target_size_for_scalable_source,
                                image_rendering,
                                tiling,
                            )
                        },
                    )
                })
                .or_else(|| {
                    Texture::new_from_image(
                        image_inner,
                        &self.canvas,
                        target_size_for_scalable_source,
                        image_rendering,
                        tiling,
                    )
                })
                .map(ItemGraphicsCacheEntry::Texture)
                .map(|cache_entry| {
                    self.colorize_image(cache_entry, item.colorize(), image_rendering, tiling)
                })
            });

            // Check if the image in the cache is loaded. If not, don't draw any image and we'll return
            // later when the callback from load_html_image has issued a repaint
            let cached_image = match image_cache_entry {
                Some(entry) if entry.as_texture().size().is_some() => entry,
                _ => {
                    return;
                }
            };

            // It's possible that our item cache contains an image but it's not colorized yet because it was only
            // placed there via the `image_size` function (which doesn't colorize). So we may have to invalidate our
            // item cache and try again.
            if !cached_image.is_colorized_image() && !item.colorize().is_transparent() {
                self.graphics_cache.release(item_rc);
                continue;
            }

            break cached_image.as_texture().clone();
        };

        let image = item.source();
        let image_id = cached_image.id;
        let orig_size = image.size().cast::<f32>();
        let buf_size = cached_image.size().unwrap_or_default().cast::<f32>();
        let source_clip_rect = item.source_clip().unwrap_or(IntRect::from_size(orig_size.cast()));

        let image_inner: &ImageInner = (&image).into();
        let fits = if let ImageInner::NineSlice(nine) = image_inner {
            i_slint_core::graphics::fit9slice(
                image.size(),
                nine.1,
                size * self.scale_factor,
                self.scale_factor,
                item.alignment(),
                item.tiling(),
            )
            .collect::<Vec<_>>()
        } else {
            vec![i_slint_core::graphics::fit(
                item.image_fit(),
                size * self.scale_factor,
                source_clip_rect,
                self.scale_factor,
                item.alignment(),
                item.tiling(),
            )]
        };

        let scale_w = buf_size.width / orig_size.width;
        let scale_h = buf_size.height / orig_size.height;

        for fit in fits {
            let (image_id, origin, texture_size) =
                if fit.tiled.is_some() && fit.clip_rect.size.cast() != orig_size {
                    let scaling_flags = match item.rendering() {
                        ImageRendering::Pixelated => femtovg::ImageFlags::NEAREST,
                        ImageRendering::Smooth | _ => femtovg::ImageFlags::empty(),
                    };
                    let texture_size = euclid::size2(
                        scale_w * fit.clip_rect.width() as f32,
                        scale_h * fit.clip_rect.height() as f32,
                    );

                    let clipped_image = self
                        .canvas
                        .borrow_mut()
                        .create_image_empty(
                            texture_size.width as usize,
                            texture_size.height as usize,
                            femtovg::PixelFormat::Rgba8,
                            femtovg::ImageFlags::PREMULTIPLIED
                                | femtovg::ImageFlags::REPEAT_X
                                | femtovg::ImageFlags::REPEAT_Y
                                | scaling_flags,
                        )
                        .expect("internal error allocating temporary texture for image tiling");

                    let mut image_rect = femtovg::Path::new();
                    image_rect.rect(0., 0., texture_size.width, texture_size.height);
                    self.canvas.borrow_mut().save_with(|canvas| {
                        canvas.reset();
                        canvas.scale(1., -1.); // Image are rendered upside down
                        canvas.translate(0., -scale_h * (fit.clip_rect.height() as f32));
                        canvas.set_render_target(femtovg::RenderTarget::Image(clipped_image));
                        canvas.global_composite_operation(femtovg::CompositeOperation::Copy);
                        canvas.fill_path(
                            &image_rect,
                            &femtovg::Paint::image(
                                image_id,
                                -scale_w * fit.clip_rect.origin.x as f32,
                                -scale_h * fit.clip_rect.origin.y as f32,
                                buf_size.cast().width,
                                buf_size.cast().height,
                                0.,
                                1.0,
                            ),
                        );
                        canvas.set_render_target(self.current_render_target());
                    });
                    self.textures_to_delete_after_flush
                        .borrow_mut()
                        .push(Texture::adopt(&self.canvas, clipped_image));
                    (clipped_image, Default::default(), texture_size)
                } else {
                    (image_id, fit.clip_rect.origin.cast::<f32>(), buf_size)
                };
            let tiled = fit.tiled.unwrap_or_default();
            let fill_paint = femtovg::Paint::image(
                image_id,
                -origin.x - tiled.x as f32,
                -origin.y - tiled.y as f32,
                texture_size.width,
                texture_size.height,
                0.0,
                1.0,
            )
            .with_anti_alias(fit.source_to_target_x != 1. || fit.source_to_target_y != 0.);

            let mut path = femtovg::Path::new();
            path.rect(
                0.,
                0.,
                scale_w * fit.size.width / fit.source_to_target_x,
                scale_h * fit.size.height / fit.source_to_target_y,
            );

            self.canvas.borrow_mut().save_with(|canvas| {
                canvas.translate(fit.offset.x, fit.offset.y);
                canvas.scale(fit.source_to_target_x / scale_w, fit.source_to_target_y / scale_h);
                canvas.fill_path(&path, &fill_paint);
            })
        }
    }

    fn brush_to_paint(&self, brush: Brush, path: &femtovg::Path) -> Option<femtovg::Paint> {
        if brush.is_transparent() {
            return None;
        }
        Some(match brush {
            Brush::SolidColor(color) => femtovg::Paint::color(to_femtovg_color(&color)),
            Brush::LinearGradient(gradient) => {
                let path_bounds = path_bounding_box(&self.canvas, path);

                let path_width = path_bounds.width();
                let path_height = path_bounds.height();

                let (start, end) = i_slint_core::graphics::line_for_angle(
                    gradient.angle(),
                    [path_width, path_height].into(),
                );

                let mut stops: Vec<_> = gradient
                    .stops()
                    .map(|stop| (stop.position, to_femtovg_color(&stop.color)))
                    .collect();

                // Add an extra stop at 1.0 with the same color as the last stop
                if let Some(last_stop) = stops.last().cloned()
                    && last_stop.0 != 1.0
                {
                    stops.push((1.0, last_stop.1));
                }

                femtovg::Paint::linear_gradient_stops(start.x, start.y, end.x, end.y, stops)
            }
            Brush::RadialGradient(gradient) => {
                let path_bounds = path_bounding_box(&self.canvas, path);

                let path_width = path_bounds.width();
                let path_height = path_bounds.height();

                let mut stops: Vec<_> = gradient
                    .stops()
                    .map(|stop| (stop.position, to_femtovg_color(&stop.color)))
                    .collect();

                // Add an extra stop at 1.0 with the same color as the last stop
                if let Some(last_stop) = stops.last().cloned()
                    && last_stop.0 != 1.0
                {
                    stops.push((1.0, last_stop.1));
                }

                femtovg::Paint::radial_gradient_stops(
                    path_width / 2.,
                    path_height / 2.,
                    0.,
                    0.5 * (path_width * path_width + path_height * path_height).sqrt(),
                    stops,
                )
            }
            Brush::ConicGradient(gradient) => {
                let path_bounds = path_bounding_box(&self.canvas, path);

                let path_width = path_bounds.width();
                let path_height = path_bounds.height();

                let stops: Vec<_> = gradient
                    .stops()
                    .map(|stop| (stop.position, to_femtovg_color(&stop.color)))
                    .collect();

                femtovg::Paint::conic_gradient_stops(path_width / 2., path_height / 2., stops)
            }
            _ => return None,
        })
    }

    fn current_render_target(&self) -> femtovg::RenderTarget {
        self.state.last().unwrap().current_render_target
    }
}

pub fn to_femtovg_color(col: &Color) -> femtovg::Color {
    femtovg::Color::rgba(col.red(), col.green(), col.blue(), col.alpha())
}
