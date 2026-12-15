/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Forces the Android host Activity into the orientation the emulated app
//! wants.
//!
//! [crate::window] tells SDL2 which orientation it wants through the
//! `SDL_IOS_ORIENTATIONS` hint and relies on SDL to forward that to the
//! Activity. That is not reliable: on some devices, and in particular when a
//! landscape app is launched from the (portrait) app picker, the Activity
//! stays in portrait. The Android compositor path always rotates the guest
//! picture by the guest's orientation, so a portrait host window shows the
//! landscape picture squeezed into a portrait window, and touches (mapped
//! through the same viewport) no longer line up with what the person sees.
//!
//! This module calls `SDLActivity.setOrientation(w, h, resizable, hint)` -
//! the very method SDL itself would call - directly over JNI, so the Activity
//! is rotated whenever the emulated orientation changes.
//!
//! The class and method ID are resolved once by [populate_jni_cache] on the
//! real SDL thread stack (a lazy `FindClass` from a guest coroutine stack
//! cannot see the app's classes, see `android_media`).

#[cfg(target_os = "android")]
mod imp {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int, c_void};
    use std::sync::OnceLock;

    extern "C" {
        // Exported by libSDL2.so on Android (SDL_system.h).
        fn SDL_AndroidGetJNIEnv() -> *mut c_void;
    }

    /// JNI function-table slot indices (`4 + <ordinal in jni.h>`).
    mod slots {
        pub const FIND_CLASS: usize = 6;
        pub const EXCEPTION_OCCURRED: usize = 15;
        pub const EXCEPTION_CLEAR: usize = 17;
        pub const NEW_GLOBAL_REF: usize = 21;
        pub const DELETE_LOCAL_REF: usize = 23;
        pub const GET_STATIC_METHOD_ID: usize = 113;
        pub const CALL_STATIC_VOID_METHOD_A: usize = 143;
        pub const NEW_STRING_UTF: usize = 167;
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union JValue {
        l: *mut c_void,
        i: c_int,
        z: u8,
        _pad: u64,
    }

    struct Jni {
        env: *mut c_void,
    }

    impl Jni {
        fn attach() -> Option<Jni> {
            // SAFETY: plain call into SDL; null is handled.
            let env = unsafe { SDL_AndroidGetJNIEnv() };
            if env.is_null() {
                None
            } else {
                Some(Jni { env })
            }
        }

        fn slot<F>(&self, index: usize) -> Option<F> {
            // SAFETY: `env` is non-null (checked in `attach`) and `index` is
            // one of `slots`, numbered after jni.h. Goes through
            // `android_jni`, which dereferences the JNIEnv* correctly.
            unsafe { crate::android_jni::table_fn(self.env, index) }
        }

        fn exception_pending(&self) -> bool {
            let Some(f): Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void> =
                self.slot(slots::EXCEPTION_OCCURRED)
            else {
                return false;
            };
            !unsafe { f(self.env) }.is_null()
        }

        fn clear_exception(&self) {
            if let Some(f) = self.slot::<unsafe extern "C" fn(*mut c_void)>(slots::EXCEPTION_CLEAR)
            {
                unsafe { f(self.env) }
            }
        }

        fn delete_local_ref(&self, obj: *mut c_void) {
            if obj.is_null() {
                return;
            }
            if let Some(f) =
                self.slot::<unsafe extern "C" fn(*mut c_void, *mut c_void)>(slots::DELETE_LOCAL_REF)
            {
                unsafe { f(self.env, obj) }
            }
        }

        fn find_class_global(&self, name: &str) -> Option<*mut c_void> {
            let name = CString::new(name).ok()?;
            let find: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void =
                self.slot(slots::FIND_CLASS)?;
            let local = unsafe { find(self.env, name.as_ptr()) };
            if local.is_null() {
                self.clear_exception();
                return None;
            }
            let new_global: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                self.slot(slots::NEW_GLOBAL_REF)?;
            let global = unsafe { new_global(self.env, local) };
            self.delete_local_ref(local);
            if global.is_null() {
                None
            } else {
                Some(global)
            }
        }

        fn get_static_method(
            &self,
            class: *mut c_void,
            name: &str,
            sig: &str,
        ) -> Option<*mut c_void> {
            let name = CString::new(name).ok()?;
            let sig = CString::new(sig).ok()?;
            let f: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                *const c_char,
                *const c_char,
            ) -> *mut c_void = self.slot(slots::GET_STATIC_METHOD_ID)?;
            let method = unsafe { f(self.env, class, name.as_ptr(), sig.as_ptr()) };
            if method.is_null() {
                self.clear_exception();
                return None;
            }
            Some(method)
        }

        fn new_string(&self, s: &str) -> *mut c_void {
            let Ok(s) = CString::new(s) else {
                return std::ptr::null_mut();
            };
            let Some(f): Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void> =
                self.slot(slots::NEW_STRING_UTF)
            else {
                return std::ptr::null_mut();
            };
            unsafe { f(self.env, s.as_ptr()) }
        }

        fn call_static_void(&self, class: *mut c_void, method: *mut c_void, args: &[JValue]) {
            let Some(f): Option<
                unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const JValue),
            > = self.slot(slots::CALL_STATIC_VOID_METHOD_A)
            else {
                return;
            };
            unsafe { f(self.env, class, method, args.as_ptr()) };
            if self.exception_pending() {
                self.clear_exception();
            }
        }
    }

    /// `SDLActivity` (global ref) and the ID of its static `setOrientation`.
    /// Stored as integers so the cache is trivially `Send + Sync`: a global
    /// reference is valid from any thread, and method IDs are process-wide.
    struct Cache {
        class: usize,
        set_orientation: usize,
    }

    static CACHE: OnceLock<Option<Cache>> = OnceLock::new();

    pub fn populate_jni_cache() {
        CACHE.get_or_init(|| {
            let Some(jni) = Jni::attach() else {
                log!("android_orientation: no JNIEnv from SDL; host rotation bridge disabled");
                return None;
            };
            let Some(class) = jni.find_class_global("org/libsdl/app/SDLActivity") else {
                log!("android_orientation: SDLActivity class not found; bridge disabled");
                return None;
            };
            let Some(method) =
                jni.get_static_method(class, "setOrientation", "(IIZLjava/lang/String;)V")
            else {
                log!("android_orientation: SDLActivity.setOrientation not found; bridge disabled");
                return None;
            };
            Some(Cache {
                class: class as usize,
                set_orientation: method as usize,
            })
        });
    }

    pub fn request_orientation(hint: &str) {
        let Some(Some(cache)) = CACHE.get() else {
            return;
        };
        let Some(jni) = Jni::attach() else {
            return;
        };
        let jhint = jni.new_string(hint);
        if jhint.is_null() {
            return;
        }
        log!(
            "android_orientation: requesting host Activity orientation for hint {:?}",
            hint
        );
        // Same arguments SDL passes: the window size only matters for a
        // fixed-size window with no hint, and the window is resizable here.
        let args = [
            JValue { i: 0 },
            JValue { i: 0 },
            JValue { z: 1 },
            JValue { l: jhint },
        ];
        jni.call_static_void(
            cache.class as *mut c_void,
            cache.set_orientation as *mut c_void,
            &args,
        );
        jni.delete_local_ref(jhint);
    }
}

/// Resolve the JNI handles. Call once from the real SDL thread stack.
pub fn populate_jni_cache() {
    #[cfg(target_os = "android")]
    imp::populate_jni_cache();
}

/// Ask the host Activity to switch to the orientation named by `hint`, an
/// `SDL_IOS_ORIENTATIONS`-style string (e.g. `"LandscapeRight"`). Does nothing
/// off Android or if the bridge could not be set up.
pub fn request_orientation(hint: &str) {
    #[cfg(target_os = "android")]
    imp::request_orientation(hint);
    #[cfg(not(target_os = "android"))]
    let _ = hint;
}
