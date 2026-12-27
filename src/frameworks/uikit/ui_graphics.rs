/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIGraphics.h`

use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::core_graphics::cg_bitmap_context::{
    CGBitmapContextCreate, CGBitmapContextCreateImage,
};
use crate::frameworks::core_graphics::cg_context::{
    CGContextRef, CGContextRelease, CGContextRetain, CGContextScaleCTM, CGContextTranslateCTM,
};
use crate::frameworks::core_graphics::cg_image::{
    kCGImageAlphaNoneSkipFirst, kCGImageAlphaPremultipliedFirst, kCGImageByteOrder32Little,
    CGImageRelease,
};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::mem::MutVoidPtr;
use crate::objc::{id, msg, msg_class, nil};
use crate::{Environment, ThreadId};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct State {
    context_stacks: HashMap<ThreadId, Vec<(CGContextRef, Option<CGFloat>)>>,
}

// MARK: - Context stack

pub fn UIGraphicsPushContext(env: &mut Environment, context: CGContextRef) {
    push_context(env, context, None);
}

fn push_context(env: &mut Environment, context: CGContextRef, image_scale: Option<CGFloat>) {
    CGContextRetain(env, context);
    env.framework_state
        .uikit
        .ui_graphics
        .context_stacks
        .entry(env.current_thread)
        .or_default()
        .push((context, image_scale));
}

pub fn UIGraphicsPopContext(env: &mut Environment) {
    let stacks = &mut env.framework_state.uikit.ui_graphics.context_stacks;
    let Some(stack) = stacks.get_mut(&env.current_thread) else {
        return;
    };
    let entry = stack.pop();
    if stack.is_empty() {
        stacks.remove(&env.current_thread);
    }
    if let Some((context, _)) = entry {
        CGContextRelease(env, context);
    }
}

fn current_context(env: &Environment) -> Option<(CGContextRef, Option<CGFloat>)> {
    env.framework_state
        .uikit
        .ui_graphics
        .context_stacks
        .get(&env.current_thread)?
        .last()
        .copied()
}

pub fn UIGraphicsGetCurrentContext(env: &mut Environment) -> CGContextRef {
    current_context(env).map_or(nil, |(context, _)| context)
}

// MARK: - Image context

/// https://developer.apple.com/documentation/uikit/uigraphicsbeginimagecontextwithoptions(_:_:_:)
fn UIGraphicsBeginImageContextWithOptions(
    env: &mut Environment,
    size: CGSize,
    opaque: bool,
    scale: CGFloat,
) {
    let scale = if scale == 0.0 {
        let screen: id = msg_class![env; UIScreen mainScreen];
        msg![env; screen scale]
    } else {
        scale
    };
    let width = (size.width * scale).ceil() as u32;
    let height = (size.height * scale).ceil() as u32;
    let alpha = if opaque {
        kCGImageAlphaNoneSkipFirst
    } else {
        kCGImageAlphaPremultipliedFirst
    };
    let context = match width.checked_mul(4) {
        Some(stride) if width > 0 && height > 0 && stride.checked_mul(height).is_some() => {
            CGBitmapContextCreate(
                env,
                MutVoidPtr::null(),
                width,
                height,
                8,
                stride,
                nil,
                kCGImageByteOrder32Little | alpha,
            )
        }
        _ => nil,
    };
    if !context.is_null() {
        CGContextTranslateCTM(env, context, 0.0, height as CGFloat);
        CGContextScaleCTM(env, context, scale, -scale);
    }
    push_context(env, context, Some(scale));
    CGContextRelease(env, context);
}

fn UIGraphicsBeginImageContext(env: &mut Environment, size: CGSize) {
    UIGraphicsBeginImageContextWithOptions(env, size, false, 1.0);
}

/// Snapshot the current image context as a UIImage.
fn UIGraphicsGetImageFromCurrentImageContext(env: &mut Environment) -> id {
    let Some((context, Some(scale))) = current_context(env) else {
        return nil;
    };
    if context.is_null() {
        return nil;
    }
    let cg_image = CGBitmapContextCreateImage(env, context);
    let ui_image: id =
        msg_class![env; UIImage imageWithCGImage:cg_image scale:scale orientation:0i32];
    CGImageRelease(env, cg_image);
    ui_image
}

fn UIGraphicsEndImageContext(env: &mut Environment) {
    if matches!(current_context(env), Some((_, Some(_)))) {
        UIGraphicsPopContext(env);
    }
}

// MARK: - PDF context (stub)

fn UIGraphicsBeginPDFContextToFile(
    _env: &mut Environment,
    _path: id, // NSString*
    _bounds: CGRect,
    _document_info: id, // NSDictionary*
) -> bool {
    log!("UIGraphicsBeginPDFContextToFile: stubbed, returning false");
    false
}

fn UIGraphicsBeginPDFContextToData(
    _env: &mut Environment,
    _data: id, // NSMutableData*
    _bounds: CGRect,
    _document_info: id, // NSDictionary*
) {
    log!("UIGraphicsBeginPDFContextToData: stubbed");
}

fn UIGraphicsEndPDFContext(_env: &mut Environment) {
    log!("UIGraphicsEndPDFContext: stubbed");
}

fn UIGraphicsBeginPDFPage(_env: &mut Environment) {
    log!("UIGraphicsBeginPDFPage: stubbed");
}

fn UIGraphicsBeginPDFPageWithInfo(
    _env: &mut Environment,
    _bounds: CGRect,
    _page_info: id, // NSDictionary*
) {
    log!("UIGraphicsBeginPDFPageWithInfo: stubbed");
}

fn UIGraphicsGetPDFContextBounds(_env: &mut Environment) -> CGRect {
    CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: 0.0,
            height: 0.0,
        },
    }
}

// MARK: - Convenience rect fill / clip (commonly called without a full context
// setup)

fn UIRectFill(env: &mut Environment, rect: CGRect) {
    let ctx = UIGraphicsGetCurrentContext(env);
    if ctx.is_null() {
        return;
    }
    crate::frameworks::core_graphics::cg_context::CGContextFillRect(env, ctx, rect);
}

fn UIRectFillUsingBlendMode(
    env: &mut Environment,
    rect: CGRect,
    _blend_mode: i32, // CGBlendMode
) {
    // Ignore blend mode — just fill.
    UIRectFill(env, rect);
}

fn UIRectFrame(env: &mut Environment, rect: CGRect) {
    let ctx = UIGraphicsGetCurrentContext(env);
    if ctx.is_null() {
        return;
    }
    // Only a 1-point border *inside* `rect`, painted with the current fill
    // colour. The interior must stay untouched: callers frame content they
    // have already drawn (e.g. a label subclass calling this after
    // [super drawRect:]).
    for edge in frame_edges(rect) {
        crate::frameworks::core_graphics::cg_context::CGContextFillRect(env, ctx, edge);
    }
}

/// Top, bottom, left and right 1-point bands of `rect`, without overlap (so
/// translucent colours aren't blended twice in the corners).
fn frame_edges(rect: CGRect) -> impl Iterator<Item = CGRect> {
    let CGRect { origin, size } = rect;
    let (x, y, w, h) = (origin.x, origin.y, size.width, size.height);
    let line_w = w.min(1.0);
    let line_h = h.min(1.0);
    let side_h = (h - 2.0 * line_h).max(0.0);
    [
        (x, y, w, line_h),
        (x, y + h - line_h, w, if h > line_h { line_h } else { 0.0 }),
        (x, y + line_h, line_w, side_h),
        (
            x + w - line_w,
            y + line_h,
            if w > line_w { line_w } else { 0.0 },
            side_h,
        ),
    ]
    .into_iter()
    .filter(|&(_, _, width, height)| width > 0.0 && height > 0.0)
    .map(|(x, y, width, height)| CGRect {
        origin: CGPoint { x, y },
        size: CGSize { width, height },
    })
}

fn UIRectClip(env: &mut Environment, rect: CGRect) {
    let ctx = UIGraphicsGetCurrentContext(env);
    if ctx.is_null() {
        return;
    }
    crate::frameworks::core_graphics::cg_context::CGContextClipToRect(env, ctx, rect);
}

pub const FUNCTIONS: FunctionExports = &[
    // Context stack
    export_c_func!(UIGraphicsPushContext(_)),
    export_c_func!(UIGraphicsPopContext()),
    export_c_func!(UIGraphicsGetCurrentContext()),
    // Image context
    export_c_func!(UIGraphicsBeginImageContext(_)),
    export_c_func!(UIGraphicsBeginImageContextWithOptions(_, _, _)),
    export_c_func!(UIGraphicsGetImageFromCurrentImageContext()),
    export_c_func!(UIGraphicsEndImageContext()),
    // PDF context stubs
    export_c_func!(UIGraphicsBeginPDFContextToFile(_, _, _)),
    export_c_func!(UIGraphicsBeginPDFContextToData(_, _, _)),
    export_c_func!(UIGraphicsEndPDFContext()),
    export_c_func!(UIGraphicsBeginPDFPage()),
    export_c_func!(UIGraphicsBeginPDFPageWithInfo(_, _)),
    export_c_func!(UIGraphicsGetPDFContextBounds()),
    // Rect helpers
    export_c_func!(UIRectFill(_)),
    export_c_func!(UIRectFillUsingBlendMode(_, _)),
    export_c_func!(UIRectFrame(_)),
    export_c_func!(UIRectClip(_)),
];
