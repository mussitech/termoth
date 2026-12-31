use crate::error::{VtError, check_result};
use crate::types::{
    ImageLayer, KittyDelta, KittyImageData, KittyImageFormat, KittyPlacement, KittyPlacementKind,
};
use core::ffi::c_void;
use core::ptr;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};
use termoth_vt_sys::{
    GHOSTTY_IMAGE_LAYER_ABOVE_TEXT, GHOSTTY_IMAGE_LAYER_BELOW_BACKGROUND,
    GHOSTTY_IMAGE_LAYER_BELOW_TEXT, GHOSTTY_IMAGE_PROTOCOL_KITTY,
    GHOSTTY_KITTY_GRAPHICS_DATA_GENERATION, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT,
    GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_GENERATION, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT,
    GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_ID, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_NUMBER,
    GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH,
    GHOSTTY_KITTY_IMAGE_FORMAT_GRAY, GHOSTTY_KITTY_IMAGE_FORMAT_GRAY_ALPHA,
    GHOSTTY_KITTY_IMAGE_FORMAT_RGB, GHOSTTY_KITTY_IMAGE_FORMAT_RGBA, GHOSTTY_NO_VALUE,
    GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR,
    GHOSTTY_RENDER_STATE_DATA_IMAGE_PLACEMENTS_GENERATION,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_X, GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_Y,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_GRID_COLS, GHOSTTY_RENDER_STATE_IMAGE_DATA_GRID_ROWS,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_GENERATION, GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_KITTY_KIND, GHOSTTY_RENDER_STATE_IMAGE_DATA_KITTY_PLACEMENT_ID,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER, GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_HEIGHT,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_WIDTH, GHOSTTY_RENDER_STATE_IMAGE_DATA_PROTOCOL,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_HEIGHT, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_WIDTH,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_X, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_Y,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_COL, GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_ROW,
    GHOSTTY_RENDER_STATE_IMAGE_DATA_Z, GHOSTTY_RENDER_STATE_KITTY_PLACEMENT_KIND_FIXED,
    GHOSTTY_RENDER_STATE_KITTY_PLACEMENT_KIND_RELATIVE,
    GHOSTTY_RENDER_STATE_KITTY_PLACEMENT_KIND_VIRTUAL, GHOSTTY_SUCCESS,
    GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, GhosttyImageLayer, GhosttyImageProtocol,
    GhosttyKittyGraphics, GhosttyKittyGraphicsImage, GhosttyKittyImageFormat, GhosttyRenderState,
    GhosttyRenderStateImageData, GhosttyRenderStateImageIterator,
    GhosttyRenderStateKittyPlacementKind, GhosttyString, GhosttyTerminal,
    ghostty_kitty_graphics_animation_tick, ghostty_kitty_graphics_get,
    ghostty_kitty_graphics_image, ghostty_kitty_graphics_image_get, ghostty_render_state_get,
    ghostty_render_state_image_get, ghostty_render_state_image_iterator_next, ghostty_terminal_get,
};

/// Maximum supported width or height (in pixels) for a single Kitty graphics image.
const MAX_KITTY_IMAGE_DIM: u32 = 8192;
/// Maximum decoded RGBA8 size (in bytes) for a single Kitty graphics image (16 MiB).
const MAX_KITTY_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum total decoded RGBA8 image bytes emitted in a single frame delta (32 MiB).
const MAX_KITTY_DELTA_BYTES: usize = 32 * 1024 * 1024;

/// Generation-tracked bridge over `libghostty-vt` 1.1.0 Kitty graphics storage and placements.
#[derive(Debug, Default)]
pub(crate) struct KittyGraphicsBridge {
    last_storage_generation: u64,
    last_placements_generation: u64,
    dirty_from_animation: bool,
    known_image_generations: BTreeMap<u32, u64>,
}

impl KittyGraphicsBridge {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        self.last_storage_generation = 0;
        self.last_placements_generation = 0;
        self.dirty_from_animation = false;
        self.known_image_generations.clear();
    }

    /// Advances active Kitty graphics animations and returns the next frame deadline (ms), if any.
    pub(crate) unsafe fn animation_tick(
        &mut self,
        terminal: GhosttyTerminal,
        now_ms: u64,
    ) -> Result<Option<u64>, VtError> {
        // SAFETY: Caller guarantees `terminal` is valid and exclusively accessed.
        let graphics = unsafe { fetch_storage(terminal)? };
        if graphics.is_null() {
            return Ok(None);
        }
        let mut next_ms: u64 = 0;
        // SAFETY: `graphics` is borrowed from `terminal` and valid during this call.
        let res =
            unsafe { ghostty_kitty_graphics_animation_tick(graphics, now_ms, &raw mut next_ms) };
        match res {
            GHOSTTY_SUCCESS => {
                self.dirty_from_animation = true;
                Ok(Some(next_ms))
            }
            GHOSTTY_NO_VALUE => Ok(None),
            other => {
                check_result(other, "kitty_graphics_animation_tick")?;
                Ok(None)
            }
        }
    }

    /// Looks up and decodes a single stored image by ID as RGBA8 pixels.
    pub(crate) unsafe fn fetch_image(
        &self,
        terminal: GhosttyTerminal,
        image_id: u32,
    ) -> Result<Option<KittyImageData>, VtError> {
        // SAFETY: Caller guarantees `terminal` is valid.
        let graphics = unsafe { fetch_storage(terminal)? };
        if graphics.is_null() {
            return Ok(None);
        }
        // SAFETY: `graphics` is valid until next terminal mutation.
        unsafe { read_image_data_bounded(graphics, image_id, MAX_KITTY_IMAGE_BYTES) }
    }

    /// Extracts incremental Kitty graphics placements and newly updated RGBA image payloads.
    pub(crate) unsafe fn extract_delta(
        &mut self,
        terminal: GhosttyTerminal,
        render_state: GhosttyRenderState,
        image_iter: GhosttyRenderStateImageIterator,
    ) -> Result<KittyDelta, VtError> {
        // SAFETY: Caller guarantees `terminal`, `render_state`, and `image_iter` are valid.
        unsafe { self.extract_delta_with_mode(terminal, render_state, image_iter, false) }
    }

    /// Extracts Kitty graphics placements and RGBA image payloads.
    ///
    /// When `force_full` is `true`, returns all currently visible placements and every referenced
    /// image payload (for full viewport snapshots on client attach) while keeping generation
    /// tracking synchronized for subsequent incremental deltas.
    pub(crate) unsafe fn extract_delta_with_mode(
        &mut self,
        terminal: GhosttyTerminal,
        render_state: GhosttyRenderState,
        image_iter: GhosttyRenderStateImageIterator,
        force_full: bool,
    ) -> Result<KittyDelta, VtError> {
        // SAFETY: Caller guarantees `terminal`, `render_state`, and `image_iter` are valid.
        let graphics = unsafe { fetch_storage(terminal)? };
        let mut storage_gen: u64 = 0;
        if !graphics.is_null() {
            // SAFETY: `storage_gen` matches `uint64_t` for `GHOSTTY_KITTY_GRAPHICS_DATA_GENERATION`.
            check_result(
                unsafe {
                    ghostty_kitty_graphics_get(
                        graphics,
                        GHOSTTY_KITTY_GRAPHICS_DATA_GENERATION,
                        (&raw mut storage_gen).cast::<c_void>(),
                    )
                },
                "kitty_graphics_get(GENERATION)",
            )?;
        }

        let mut placements_gen: u64 = 0;
        // SAFETY: `placements_gen` matches `uint64_t` for `IMAGE_PLACEMENTS_GENERATION`.
        check_result(
            unsafe {
                ghostty_render_state_get(
                    render_state,
                    GHOSTTY_RENDER_STATE_DATA_IMAGE_PLACEMENTS_GENERATION,
                    (&raw mut placements_gen).cast::<c_void>(),
                )
            },
            "render_state_get(IMAGE_PLACEMENTS_GENERATION)",
        )?;

        let generations_changed = force_full
            || self.dirty_from_animation
            || storage_gen != self.last_storage_generation
            || placements_gen != self.last_placements_generation;

        if !generations_changed {
            return Ok(KittyDelta {
                storage_generation: storage_gen,
                placements_generation: placements_gen,
                changed: false,
                images: Vec::new(),
                placements: Vec::new(),
            });
        }

        // Populate the reusable render-state image iterator.
        let mut iter_handle = image_iter;
        // SAFETY: `iter_handle` is a pre-allocated `GhosttyRenderStateImageIterator`.
        check_result(
            unsafe {
                ghostty_render_state_get(
                    render_state,
                    GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR,
                    (&raw mut iter_handle).cast::<c_void>(),
                )
            },
            "render_state_get(IMAGE_ITERATOR)",
        )?;

        let mut placements = Vec::new();
        let mut referenced_ids = BTreeSet::new();
        let mut updated_ids = BTreeSet::new();

        // SAFETY: `iter_handle` was populated from `render_state` above.
        while unsafe { ghostty_render_state_image_iterator_next(iter_handle) } {
            let mut protocol: GhosttyImageProtocol = -1;
            // SAFETY: `protocol` matches `GhosttyImageProtocol`.
            check_result(
                unsafe {
                    ghostty_render_state_image_get(
                        iter_handle,
                        GHOSTTY_RENDER_STATE_IMAGE_DATA_PROTOCOL,
                        (&raw mut protocol).cast::<c_void>(),
                    )
                },
                "render_state_image_get(PROTOCOL)",
            )?;
            if protocol != GHOSTTY_IMAGE_PROTOCOL_KITTY {
                continue;
            }

            // SAFETY: `iter_handle` is positioned on a valid Kitty image entry
            // from `ghostty_render_state_image_iterator_next`.
            let placement = unsafe { read_kitty_placement(iter_handle)? };

            referenced_ids.insert(placement.image_id);
            if force_full
                || self
                    .known_image_generations
                    .get(&placement.image_id)
                    .copied()
                    != Some(placement.image_generation)
            {
                updated_ids.insert(placement.image_id);
            }

            placements.push(placement);
        }

        // Per render.h, placements must be sorted by (layer, z_index) before drawing.
        placements.sort_by_key(|p| (p.layer, p.z_index, p.image_id, p.placement_id));

        let mut images = Vec::with_capacity(updated_ids.len());
        let mut remaining_delta_bytes = MAX_KITTY_DELTA_BYTES;
        if !graphics.is_null() {
            for image_id in updated_ids {
                // SAFETY: `graphics` is valid until next terminal mutation.
                if let Some(img) =
                    unsafe { read_image_data_bounded(graphics, image_id, remaining_delta_bytes)? }
                {
                    remaining_delta_bytes =
                        remaining_delta_bytes.saturating_sub(img.rgba_pixels.len());
                    self.known_image_generations
                        .insert(image_id, img.generation);
                    images.push(img);
                }
            }
        }

        // Prune generation cache entries for images no longer placed.
        self.known_image_generations
            .retain(|id, _| referenced_ids.contains(id));

        self.last_storage_generation = storage_gen;
        self.last_placements_generation = placements_gen;
        self.dirty_from_animation = false;

        let changed = !force_full || !placements.is_empty() || !images.is_empty();
        Ok(KittyDelta {
            storage_generation: storage_gen,
            placements_generation: placements_gen,
            changed,
            images,
            placements,
        })
    }
}

unsafe fn fetch_storage(terminal: GhosttyTerminal) -> Result<GhosttyKittyGraphics, VtError> {
    let mut graphics: GhosttyKittyGraphics = ptr::null_mut();
    // SAFETY: Caller guarantees `terminal` is valid; `graphics` matches `GhosttyKittyGraphics`.
    let res = unsafe {
        ghostty_terminal_get(
            terminal,
            GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS,
            (&raw mut graphics).cast::<c_void>(),
        )
    };
    check_result(res, "terminal_get(KITTY_GRAPHICS)")?;
    Ok(graphics)
}

unsafe fn read_image_data_bounded(
    graphics: GhosttyKittyGraphics,
    image_id: u32,
    max_rgba_bytes: usize,
) -> Result<Option<KittyImageData>, VtError> {
    // SAFETY: Caller guarantees `graphics` is valid.
    let img: GhosttyKittyGraphicsImage =
        unsafe { ghostty_kitty_graphics_image(graphics, image_id) };
    if img.is_null() {
        return Ok(None);
    }

    let mut id: u32 = 0;
    let mut number: u32 = 0;
    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut format_raw: GhosttyKittyImageFormat = 0;
    let mut generation: u64 = 0;
    let mut pixels = GhosttyString::default();

    // SAFETY: `img` is non-null and every output pointer matches its `GhosttyKittyGraphicsImageData` type.
    unsafe {
        check_result(
            ghostty_kitty_graphics_image_get(
                img,
                GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_ID,
                (&raw mut id).cast::<c_void>(),
            ),
            "kitty_image_get(ID)",
        )?;
        check_result(
            ghostty_kitty_graphics_image_get(
                img,
                GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_NUMBER,
                (&raw mut number).cast::<c_void>(),
            ),
            "kitty_image_get(NUMBER)",
        )?;
        check_result(
            ghostty_kitty_graphics_image_get(
                img,
                GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH,
                (&raw mut width).cast::<c_void>(),
            ),
            "kitty_image_get(WIDTH)",
        )?;
        check_result(
            ghostty_kitty_graphics_image_get(
                img,
                GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT,
                (&raw mut height).cast::<c_void>(),
            ),
            "kitty_image_get(HEIGHT)",
        )?;
        check_result(
            ghostty_kitty_graphics_image_get(
                img,
                GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT,
                (&raw mut format_raw).cast::<c_void>(),
            ),
            "kitty_image_get(FORMAT)",
        )?;
        check_result(
            ghostty_kitty_graphics_image_get(
                img,
                GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_GENERATION,
                (&raw mut generation).cast::<c_void>(),
            ),
            "kitty_image_get(GENERATION)",
        )?;

        let px_res = ghostty_kitty_graphics_image_get(
            img,
            GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS,
            (&raw mut pixels).cast::<c_void>(),
        );
        if px_res == GHOSTTY_NO_VALUE {
            return Ok(None);
        }
        check_result(px_res, "kitty_image_get(PIXELS)")?;
    }

    if width == 0 || height == 0 {
        return Err(VtError::InvalidValue {
            context: "kitty_image_zero_dim",
        });
    }
    if width > MAX_KITTY_IMAGE_DIM || height > MAX_KITTY_IMAGE_DIM {
        return Err(VtError::LimitExceeded {
            context: "kitty_image_dim",
        });
    }

    let source_format = match format_raw {
        GHOSTTY_KITTY_IMAGE_FORMAT_RGB => KittyImageFormat::Rgb,
        GHOSTTY_KITTY_IMAGE_FORMAT_RGBA => KittyImageFormat::Rgba,
        GHOSTTY_KITTY_IMAGE_FORMAT_GRAY_ALPHA => KittyImageFormat::GrayAlpha,
        GHOSTTY_KITTY_IMAGE_FORMAT_GRAY => KittyImageFormat::Gray,
        _ => {
            return Err(VtError::InvalidValue {
                context: "kitty_image_get(FORMAT)",
            });
        }
    };

    let width_usize = usize::try_from(width).map_err(|_| VtError::LimitExceeded {
        context: "kitty_image_width",
    })?;
    let height_usize = usize::try_from(height).map_err(|_| VtError::LimitExceeded {
        context: "kitty_image_height",
    })?;
    let pixel_count = width_usize
        .checked_mul(height_usize)
        .ok_or(VtError::LimitExceeded {
            context: "kitty_image_pixel_count",
        })?;
    let expected_rgba_len = pixel_count.checked_mul(4).ok_or(VtError::LimitExceeded {
        context: "kitty_image_rgba_len",
    })?;
    if expected_rgba_len > MAX_KITTY_IMAGE_BYTES {
        return Err(VtError::LimitExceeded {
            context: "kitty_image_max_bytes",
        });
    }
    if expected_rgba_len > max_rgba_bytes {
        return Err(VtError::LimitExceeded {
            context: "kitty_delta_max_bytes",
        });
    }

    let src_bpp: usize = match source_format {
        KittyImageFormat::Rgba => 4,
        KittyImageFormat::Rgb => 3,
        KittyImageFormat::GrayAlpha => 2,
        KittyImageFormat::Gray => 1,
    };
    let expected_src_len = pixel_count
        .checked_mul(src_bpp)
        .ok_or(VtError::LimitExceeded {
            context: "kitty_image_src_len",
        })?;
    if pixels.ptr.is_null() || pixels.len != expected_src_len {
        return Err(VtError::InvalidValue {
            context: "kitty_image_pixels_len",
        });
    }

    // SAFETY: `pixels.ptr` is non-null and borrows `expected_src_len` decoded bytes
    // owned by terminal storage until the next terminal mutation.
    let raw_bytes = unsafe { slice::from_raw_parts(pixels.ptr, expected_src_len) };

    let rgba_pixels = normalize_to_rgba8(source_format, raw_bytes, expected_rgba_len)?;
    if rgba_pixels.len() != expected_rgba_len {
        return Err(VtError::InvalidValue {
            context: "kitty_image_rgba_len_mismatch",
        });
    }

    Ok(Some(KittyImageData {
        image_id: id,
        image_number: number,
        generation,
        width,
        height,
        source_format,
        rgba_pixels,
    }))
}

fn normalize_to_rgba8(
    format: KittyImageFormat,
    raw: &[u8],
    expected_rgba_len: usize,
) -> Result<Vec<u8>, VtError> {
    let out = match format {
        KittyImageFormat::Rgba => {
            if raw.len() != expected_rgba_len {
                return Err(VtError::InvalidValue {
                    context: "kitty_image_rgba_len",
                });
            }
            raw.to_vec()
        }
        KittyImageFormat::Rgb => {
            let (chunks, remainder) = raw.as_chunks::<3>();
            if !remainder.is_empty() {
                return Err(VtError::InvalidValue {
                    context: "kitty_image_rgb_len",
                });
            }
            let mut out = Vec::with_capacity(expected_rgba_len);
            for &[r, g, b] in chunks {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        KittyImageFormat::GrayAlpha => {
            let (chunks, remainder) = raw.as_chunks::<2>();
            if !remainder.is_empty() {
                return Err(VtError::InvalidValue {
                    context: "kitty_image_gray_alpha_len",
                });
            }
            let mut out = Vec::with_capacity(expected_rgba_len);
            for &[g, a] in chunks {
                out.extend_from_slice(&[g, g, g, a]);
            }
            out
        }
        KittyImageFormat::Gray => {
            let mut out = Vec::with_capacity(expected_rgba_len);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
    };
    if out.len() != expected_rgba_len {
        return Err(VtError::InvalidValue {
            context: "kitty_image_rgba_len",
        });
    }
    Ok(out)
}

unsafe fn read_kitty_placement(
    iter_handle: GhosttyRenderStateImageIterator,
) -> Result<KittyPlacement, VtError> {
    // SAFETY: Caller guarantees `iter_handle` is positioned on a valid Kitty
    // render-state image item, and every `GHOSTTY_RENDER_STATE_IMAGE_DATA_*`
    // tag matches the scalar type expected by its `read_image_field_*` helper.
    unsafe {
        let image_id = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID,
            "image.id",
        )?;
        let image_generation = read_image_field_u64(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_GENERATION,
            "image.generation",
        )?;
        let layer = map_image_layer(read_image_field_i32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER,
            "image.layer",
        )?);
        let z_index =
            read_image_field_i32(iter_handle, GHOSTTY_RENDER_STATE_IMAGE_DATA_Z, "image.z")?;
        let viewport_col = read_image_field_i32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_COL,
            "image.viewport_col",
        )?;
        let viewport_row = read_image_field_i32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_ROW,
            "image.viewport_row",
        )?;
        let grid_cols = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_GRID_COLS,
            "image.grid_cols",
        )?;
        let grid_rows = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_GRID_ROWS,
            "image.grid_rows",
        )?;
        let cell_offset_x = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_X,
            "image.cell_offset_x",
        )?;
        let cell_offset_y = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_Y,
            "image.cell_offset_y",
        )?;
        let pixel_width = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_WIDTH,
            "image.pixel_width",
        )?;
        let pixel_height = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_HEIGHT,
            "image.pixel_height",
        )?;
        let source_x = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_X,
            "image.source_x",
        )?;
        let source_y = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_Y,
            "image.source_y",
        )?;
        let source_width = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_WIDTH,
            "image.source_width",
        )?;
        let source_height = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_HEIGHT,
            "image.source_height",
        )?;
        let placement_id = read_image_field_u32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_KITTY_PLACEMENT_ID,
            "image.kitty_placement_id",
        )?;
        let kind = map_placement_kind(read_image_field_i32(
            iter_handle,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_KITTY_KIND,
            "image.kitty_kind",
        )?);

        Ok(KittyPlacement {
            image_id,
            placement_id,
            image_generation,
            layer,
            z_index,
            viewport_col,
            viewport_row,
            grid_cols,
            grid_rows,
            cell_offset_x,
            cell_offset_y,
            pixel_width,
            pixel_height,
            source_x,
            source_y,
            source_width,
            source_height,
            kind,
        })
    }
}

unsafe fn read_image_field_u32(
    iter: GhosttyRenderStateImageIterator,
    key: GhosttyRenderStateImageData,
    context: &'static str,
) -> Result<u32, VtError> {
    let mut val: u32 = 0;
    // SAFETY: Caller ensures `iter` is positioned and `key` produces `u32`.
    let res = unsafe { ghostty_render_state_image_get(iter, key, (&raw mut val).cast::<c_void>()) };
    check_result(res, context)?;
    Ok(val)
}

unsafe fn read_image_field_u64(
    iter: GhosttyRenderStateImageIterator,
    key: GhosttyRenderStateImageData,
    context: &'static str,
) -> Result<u64, VtError> {
    let mut val: u64 = 0;
    // SAFETY: Caller ensures `iter` is positioned and `key` produces `u64`.
    let res = unsafe { ghostty_render_state_image_get(iter, key, (&raw mut val).cast::<c_void>()) };
    check_result(res, context)?;
    Ok(val)
}

unsafe fn read_image_field_i32(
    iter: GhosttyRenderStateImageIterator,
    key: GhosttyRenderStateImageData,
    context: &'static str,
) -> Result<i32, VtError> {
    let mut val: i32 = 0;
    // SAFETY: Caller ensures `iter` is positioned and `key` produces `i32`/`c_int`.
    let res = unsafe { ghostty_render_state_image_get(iter, key, (&raw mut val).cast::<c_void>()) };
    check_result(res, context)?;
    Ok(val)
}

fn map_image_layer(raw: GhosttyImageLayer) -> ImageLayer {
    match raw {
        GHOSTTY_IMAGE_LAYER_BELOW_BACKGROUND => ImageLayer::BelowBackground,
        GHOSTTY_IMAGE_LAYER_BELOW_TEXT => ImageLayer::BelowText,
        GHOSTTY_IMAGE_LAYER_ABOVE_TEXT => ImageLayer::AboveText,
        _ => ImageLayer::AboveText,
    }
}

fn map_placement_kind(raw: GhosttyRenderStateKittyPlacementKind) -> KittyPlacementKind {
    match raw {
        GHOSTTY_RENDER_STATE_KITTY_PLACEMENT_KIND_VIRTUAL => KittyPlacementKind::Virtual,
        GHOSTTY_RENDER_STATE_KITTY_PLACEMENT_KIND_RELATIVE => KittyPlacementKind::Relative,
        GHOSTTY_RENDER_STATE_KITTY_PLACEMENT_KIND_FIXED => KittyPlacementKind::Fixed,
        _ => KittyPlacementKind::Fixed,
    }
}
