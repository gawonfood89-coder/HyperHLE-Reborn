/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIActivityIndicatorView`.

use crate::frameworks::core_graphics::cg_context::{
    CGContextFillEllipseInRect, CGContextSetRGBFillColor,
};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::NSInteger;
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, objc_classes, ClassExports, NSZonePtr,
};
use super::ui_graphics::UIGraphicsGetCurrentContext;

type UIActivityIndicatorViewStyle = NSInteger;

#[derive(Default)]
pub struct UIActivityIndicatorViewHostObject {
    superclass: super::ui_view::UIViewHostObject,
    animating: bool,
    hides_when_stopped: bool,
    style: UIActivityIndicatorViewStyle,
}
impl_HostObject_with_superclass!(UIActivityIndicatorViewHostObject);

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIActivityIndicatorView: UIView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIActivityIndicatorViewHostObject {
        superclass: Default::default(),
        animating: false,
        hides_when_stopped: true, // По умолчанию в iOS это свойство равно YES
        style: 0, // UIActivityIndicatorViewStyleWhiteLarge
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithActivityIndicatorStyle:(UIActivityIndicatorViewStyle)_style {
    // Вызываем базовый init
    let _: id = msg![env; this init];
    // Устанавливаем стиль (пока просто заглушка, если нужно расширить)
    let _: () = msg![env; this setActivityIndicatorViewStyle: _style];
    // UIKit gives the indicator a default size; with no size nothing can be drawn.
    let default_frame = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: 37.0,
            height: 37.0,
        },
    };
    let _: () = msg![env; this setFrame:default_frame];
    this
}

- (())setActivityIndicatorViewStyle:(UIActivityIndicatorViewStyle)style {
    env.objc.borrow_mut::<UIActivityIndicatorViewHostObject>(this).style = style;
}
- (UIActivityIndicatorViewStyle)activityIndicatorViewStyle {
    env.objc.borrow::<UIActivityIndicatorViewHostObject>(this).style
}

- (())startAnimating {
    let host = env.objc.borrow_mut::<UIActivityIndicatorViewHostObject>(this);
    host.animating = true;

    // Если индикатор запускается, он должен стать видимым
    let _: () = msg![env; this setHidden: false];
    let _: () = msg![env; this setNeedsDisplay];

    // Diagnostics: is the indicator attached to a view (superview) and how big is it?
    let superview: id = msg![env; this superview];
    let frame: CGRect = msg![env; this frame];
    // CGRect is a packed struct: copy the fields out instead of borrowing them for formatting.
    let (fx, fy): (CGFloat, CGFloat) = (frame.origin.x, frame.origin.y);
    let (fw, fh): (CGFloat, CGFloat) = (frame.size.width, frame.size.height);
    log!(
        "UIActivityIndicatorView: started animating [{:?}] superview={:?} frame=({:.0},{:.0} {:.0}x{:.0})",
        this,
        superview,
        fx,
        fy,
        fw,
        fh
    );
}

- (())stopAnimating {
    let host = env.objc.borrow_mut::<UIActivityIndicatorViewHostObject>(this);
    host.animating = false;
    let hides = host.hides_when_stopped;

    log!("UIActivityIndicatorView: stopped animating [{:?}]", this);

    // Если установлен флаг hidesWhenStopped, скрываем View
    if hides {
        let _: () = msg![env; this setHidden: true];
    }
}

- (())drawRect:(CGRect)rect {
    let animating = env.objc.borrow::<UIActivityIndicatorViewHostObject>(this).animating;
    if !animating {
        return;
    }
    let ctx = UIGraphicsGetCurrentContext(env);
    // Grey ring with an orange core, roughly the look of the game's loading spinner.
    CGContextSetRGBFillColor(env, ctx, 0.8, 0.8, 0.8, 1.0);
    CGContextFillEllipseInRect(env, ctx, rect);
    let inset: CGFloat = rect.size.width.min(rect.size.height) * 0.2;
    let core = CGRect {
        origin: CGPoint {
            x: rect.origin.x + inset,
            y: rect.origin.y + inset,
        },
        size: CGSize {
            width: rect.size.width - 2.0 * inset,
            height: rect.size.height - 2.0 * inset,
        },
    };
    CGContextSetRGBFillColor(env, ctx, 1.0, 0.55, 0.1, 1.0);
    CGContextFillEllipseInRect(env, ctx, core);
}

- (bool)isAnimating {
    env.objc.borrow::<UIActivityIndicatorViewHostObject>(this).animating
}

- (())setHidesWhenStopped:(bool)hides {
    env.objc.borrow_mut::<UIActivityIndicatorViewHostObject>(this).hides_when_stopped = hides;
}

- (bool)hidesWhenStopped {
    env.objc.borrow::<UIActivityIndicatorViewHostObject>(this).hides_when_stopped
}

@end

};
