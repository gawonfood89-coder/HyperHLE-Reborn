/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0.
 * If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
#![allow(dead_code)]
//! `CFSocket`

use super::cf_allocator::{kCFAllocatorDefault, CFAllocatorRef};
use super::cf_data::{CFDataGetBytePtr, CFDataGetLength};
use super::cf_run_loop::CFRunLoopSourceHostObject;
use super::{CFIndex, CFRelease, CFRetain, CFTypeRef};
use crate::abi::{CallFromHost, GuestFunction};
use crate::dyld::{export_c_func, FunctionExports};
use crate::mem::{ConstVoidPtr, MutPtr, MutVoidPtr, SafeRead};
use crate::objc::{nil, objc_classes, ClassExports, HostObject};
use crate::Environment;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// The offline fake server is only enabled for the apps that need it (set at
/// app launch); everything else keeps the original behaviour where creating a
/// socket fails.
pub static FAKE_SERVER_ENABLED: AtomicBool = AtomicBool::new(false);

pub type CFSocketRef = CFTypeRef;
pub type CFSocketNativeHandle = i32;
pub type CFSocketCallBackType = u32;
pub type CFSocketError = i32;

// CFSocketCallBackType flags
const kCFSocketNoCallBack: CFSocketCallBackType = 0;
const kCFSocketReadCallBack: CFSocketCallBackType = 1;
const kCFSocketAcceptCallBack: CFSocketCallBackType = 2;
const kCFSocketDataCallBack: CFSocketCallBackType = 3;
const kCFSocketConnectCallBack: CFSocketCallBackType = 4;
const kCFSocketWriteCallBack: CFSocketCallBackType = 8;

// CFSocketError values
const kCFSocketSuccess: CFSocketError = 0;
const kCFSocketError: CFSocketError = -1;
const kCFSocketTimeout: CFSocketError = -2;

// CFRunLoopSource — opaque stub ref reused from CFTypeRef
pub type CFRunLoopSourceRef = CFTypeRef;

/// `CFSocketContext` (version 0).
#[repr(C, packed)]
pub struct CFSocketContext {
    pub version: CFIndex,
    pub info: MutVoidPtr,
    pub retain: GuestFunction,
    pub release: GuestFunction,
    pub copyDescription: GuestFunction,
}
unsafe impl SafeRead for CFSocketContext {}

#[derive(Default)]
struct CFSocketHostObject {
    native_handle: CFSocketNativeHandle,
    callout: GuestFunction,
    info: MutVoidPtr,
    callback_types: CFSocketCallBackType,
    valid: bool,
    connected: bool,
}
impl HostObject for CFSocketHostObject {}

/// Offline "fake server" socket events waiting to be delivered to the guest's
/// `CFSocketCallBack` from the main run loop. Socket references are kept as
/// raw guest addresses and are retained while queued.
enum PendingEvent {
    Connect(u32),
    Data(u32, Vec<u8>),
}
static PENDING_EVENTS: Mutex<Vec<PendingEvent>> = Mutex::new(Vec::new());

fn queue_event(event: PendingEvent) {
    PENDING_EVENTS.lock().unwrap().push(event);
}

/// Offline fake server. Receives the bytes the game sent and returns the reply
/// packets to hand back through the socket's data callback.
fn fake_server_replies(sent: &[u8]) -> Vec<Vec<u8>> {
    // Wire format (little endian), both directions:
    //   u32 total length (including this header), u16 0xffff, u16 opcode, body.
    let mut replies = Vec::new();
    let mut offset = 0;
    while offset + 8 <= sent.len() {
        let len = u32::from_le_bytes([
            sent[offset],
            sent[offset + 1],
            sent[offset + 2],
            sent[offset + 3],
        ]) as usize;
        if len < 8 || offset + len > sent.len() {
            break;
        }
        let opcode = u16::from_le_bytes([sent[offset + 6], sent[offset + 7]]);
        log!(
            "Fake server: request opcode {} ({} bytes)",
            opcode,
            len
        );
        match opcode {
            // Login request (device id, country, language, model, OS version,
            // bundle id). Answer with a successful login response (opcode 1):
            //   u16 opcode, u8 result (0 = ok), 10 byte session id,
            //   u32 (stored by the app), u8 flag.
            0 => {
                let mut payload = Vec::new();
                payload.extend_from_slice(&1u16.to_le_bytes());
                payload.push(0);
                payload.extend_from_slice(&[0u8; 10]);
                payload.extend_from_slice(&0u32.to_le_bytes());
                payload.push(0);
                let total = (6 + payload.len()) as u32;
                let mut frame = Vec::new();
                frame.extend_from_slice(&total.to_le_bytes());
                frame.extend_from_slice(&0xffffu16.to_le_bytes());
                frame.extend_from_slice(&payload);
                replies.push(frame);
            }
            // Request 88 (0x58, no body): the app asks for its list of owned
            // entries (done on every login, so a purchase has to be reported
            // here every time or the character locks again). The response
            // (opcode 0x59) is: u8 result (0 = ok), then
            // `u8 count; count x { u32 id; u8 n; n x u32 value }`.
            // The app treats an entry holding the value 0 as "locked
            // character already bought", so always report it as owned.
            88 => {
                let mut payload = Vec::new();
                payload.extend_from_slice(&0x59u16.to_le_bytes());
                payload.push(0); // result: ok
                payload.push(1); // one owned entry
                payload.extend_from_slice(&0u32.to_le_bytes()); // entry id
                payload.push(2); // two values
                payload.extend_from_slice(&0u32.to_le_bytes());
                payload.extend_from_slice(&3u32.to_le_bytes()); // "locked character bought" check
                let total = (6 + payload.len()) as u32;
                let mut frame = Vec::new();
                frame.extend_from_slice(&total.to_le_bytes());
                frame.extend_from_slice(&0xffffu16.to_le_bytes());
                frame.extend_from_slice(&payload);
                replies.push(frame);
            }
            // Request 82 (0x52, one byte body): product list. Response
            // opcode 0x53:
            //   u8 result (0 = ok), u8 flag (must be non-zero), u8 capacity,
            //   u8 entry count, then the entries:
            //     u32 type, u8, u8 m + m x u32, u32 k + k bytes, u8 p + p bytes,
            //     u32, u32 (id/price), u8, u8, u16.
            // The app looks for an entry of type 3 and then offers to "buy" it
            // (this is the locked character), so provide one free entry.
            82 => {
                let mut payload = Vec::new();
                payload.extend_from_slice(&0x53u16.to_le_bytes());
                payload.extend_from_slice(&[0, 1, 1, 1]);
                payload.extend_from_slice(&3u32.to_le_bytes()); // type
                payload.push(0); // u8
                payload.push(0); // m = 0
                payload.extend_from_slice(&0u32.to_le_bytes()); // k = 0
                payload.push(0); // p = 0
                payload.extend_from_slice(&0u32.to_le_bytes()); // +0x24
                payload.extend_from_slice(&0u32.to_le_bytes()); // +0x28 price/id
                payload.push(0); // +0x2c
                payload.push(0); // +0x2d
                payload.extend_from_slice(&0u16.to_le_bytes()); // +0x2e
                let total = (6 + payload.len()) as u32;
                let mut frame = Vec::new();
                frame.extend_from_slice(&total.to_le_bytes());
                frame.extend_from_slice(&0xffffu16.to_le_bytes());
                frame.extend_from_slice(&payload);
                replies.push(frame);
            }
            // Request 86 (0x56, body: u8 product type, u32 product id): buy a
            // product. Response opcode 0x57:
            //   u8 result (0 = ok), u8 count, count x u32 acquired ids,
            //   [u32, only when count != 0], u32 new balance.
            // Report the requested product as acquired and keep the balance.
            86 => {
                // The ownership check the locked character uses looks for the
                // product *type* (3) among the owned values, so report that.
                let product_type = if len >= 9 { sent[offset + 8] as u32 } else { 3 };
                let mut payload = Vec::new();
                payload.extend_from_slice(&0x57u16.to_le_bytes());
                payload.push(0); // result: ok
                payload.push(1); // one acquired value
                payload.extend_from_slice(&product_type.to_le_bytes());
                payload.extend_from_slice(&0u32.to_le_bytes()); // extra value
                payload.extend_from_slice(&0u32.to_le_bytes()); // new balance
                let total = (6 + payload.len()) as u32;
                let mut frame = Vec::new();
                frame.extend_from_slice(&total.to_le_bytes());
                frame.extend_from_slice(&0xffffu16.to_le_bytes());
                frame.extend_from_slice(&payload);
                replies.push(frame);
            }
            // Request 76 (0x4c, two byte body). Response opcode 0x4d: u8 result.
            // Result 0 makes the app simply continue with its next step
            // (result 1 would carry a data blob, which is not needed here).
            76 => {
                let mut payload = Vec::new();
                payload.extend_from_slice(&0x4du16.to_le_bytes());
                payload.push(0);
                let total = (6 + payload.len()) as u32;
                let mut frame = Vec::new();
                frame.extend_from_slice(&total.to_le_bytes());
                frame.extend_from_slice(&0xffffu16.to_le_bytes());
                frame.extend_from_slice(&payload);
                replies.push(frame);
            }
            // Request 110 (0x6e, no body). Response opcode 0x6f: u8 result
            // (0 = ok), u32 entry count followed by the entries. Send no
            // entries.
            110 => {
                let mut payload = Vec::new();
                payload.extend_from_slice(&0x6fu16.to_le_bytes());
                payload.push(0);
                payload.extend_from_slice(&0u32.to_le_bytes());
                let total = (6 + payload.len()) as u32;
                let mut frame = Vec::new();
                frame.extend_from_slice(&total.to_le_bytes());
                frame.extend_from_slice(&0xffffu16.to_le_bytes());
                frame.extend_from_slice(&payload);
                replies.push(frame);
            }
            // Request 114 (0x72, one byte body): end of the session. Response
            // opcode 0x73: u8 result (0 = ok). The app then closes the
            // connection itself and marks the request as successful.
            114 => {
                let mut payload = Vec::new();
                payload.extend_from_slice(&0x73u16.to_le_bytes());
                payload.push(0);
                let total = (6 + payload.len()) as u32;
                let mut frame = Vec::new();
                frame.extend_from_slice(&total.to_le_bytes());
                frame.extend_from_slice(&0xffffu16.to_le_bytes());
                frame.extend_from_slice(&payload);
                replies.push(frame);
            }
            // Requests 4, 6, 8, 10 and 94 form a chain of steps the app runs after
            // login (the 64 byte request 4 carries the selected character's
            // data). Each response (opcode request + 1) is just a result
            // byte; 0 makes the app send the next step.
            4 | 6 | 8 | 10 | 94 => {
                let mut payload = Vec::new();
                payload.extend_from_slice(&(opcode + 1).to_le_bytes());
                payload.push(0);
                let total = (6 + payload.len()) as u32;
                let mut frame = Vec::new();
                frame.extend_from_slice(&total.to_le_bytes());
                frame.extend_from_slice(&0xffffu16.to_le_bytes());
                frame.extend_from_slice(&payload);
                replies.push(frame);
            }
            // Every request seen so far is answered with opcode request + 1,
            // so treat any other even request the same way: result 0 followed
            // by zero padding (empty lists, cleared flags). Opcode 180 is the
            // keep-alive and gets no reply.
            other if other % 2 == 0 && other != 180 && other < 300 => {
                log!(
                    "Fake server: no specific reply for opcode {}, sending a generic result-0 reply (opcode {})",
                    other,
                    other + 1
                );
                let mut payload = Vec::new();
                payload.extend_from_slice(&(other + 1).to_le_bytes());
                payload.push(0); // result: ok
                payload.extend_from_slice(&[0u8; 48]);
                let total = (6 + payload.len()) as u32;
                let mut frame = Vec::new();
                frame.extend_from_slice(&total.to_le_bytes());
                frame.extend_from_slice(&0xffffu16.to_le_bytes());
                frame.extend_from_slice(&payload);
                replies.push(frame);
            }
            _ => {}
        }
        offset += len;
    }
    replies
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect::<String>()
}

fn cfdata_bytes(env: &mut Environment, data: CFTypeRef) -> Vec<u8> {
    if data.is_null() {
        return Vec::new();
    }
    let len = CFDataGetLength(env, data);
    if len <= 0 {
        return Vec::new();
    }
    let ptr = CFDataGetBytePtr(env, data);
    env.mem.bytes_at(ptr, len as u32).to_vec()
}

/// Called from the main run loop each iteration: delivers queued socket events
/// to the guest's callbacks.
pub fn deliver_pending(env: &mut Environment) {
    let events: Vec<PendingEvent> = {
        let mut guard = PENDING_EVENTS.lock().unwrap();
        if guard.is_empty() {
            return;
        }
        std::mem::take(&mut *guard)
    };
    for event in events {
        let (bits, data) = match event {
            PendingEvent::Connect(bits) => (bits, None),
            PendingEvent::Data(bits, bytes) => (bits, Some(bytes)),
        };
        let s: CFSocketRef = CFSocketRef::from_bits(bits);
        let (callout, info, types, valid) = {
            let host = env.objc.borrow::<CFSocketHostObject>(s);
            (host.callout, host.info, host.callback_types, host.valid)
        };
        if valid && !callout.to_ptr().is_null() {
            match data {
                None => {
                    if types & kCFSocketConnectCallBack != 0 {
                        log!("CFSocket: delivering connect callback (success)");
                        let _: () = callout.call_from_host(
                            env,
                            (s, kCFSocketConnectCallBack, nil, MutVoidPtr::null(), info),
                        );
                    }
                    // The app only considers the socket connected once it has seen
                    // both the connect callback and a write callback (the socket
                    // becoming writable), so deliver the write callback too.
                    if types & kCFSocketWriteCallBack != 0 {
                        log!("CFSocket: delivering write callback (socket writable)");
                        let _: () = callout.call_from_host(
                            env,
                            (s, kCFSocketWriteCallBack, nil, MutVoidPtr::null(), info),
                        );
                    }
                }
                Some(bytes) => {
                    if types & kCFSocketDataCallBack == kCFSocketDataCallBack {
                        log!(
                            "CFSocket: delivering {} reply bytes: {}",
                            bytes.len(),
                            hex(&bytes[..bytes.len().min(256)])
                        );
                        let size = bytes.len() as u32;
                        let buf: MutVoidPtr = env.mem.alloc(size.max(1));
                        env.mem
                            .bytes_at_mut(buf.cast::<u8>(), size)
                            .copy_from_slice(&bytes);
                        let cfdata = super::cf_data::CFDataCreate(
                            env,
                            kCFAllocatorDefault,
                            buf.cast::<u8>().cast_const(),
                            size as CFIndex,
                        );
                        env.mem.free(buf);
                        let _: () = callout.call_from_host(
                            env,
                            (s, kCFSocketDataCallBack, nil, cfdata.cast_void(), info),
                        );
                        CFRelease(env, cfdata);
                    }
                }
            }
        }
        CFRelease(env, s);
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation _touchHLE_CFSocket: NSObject
- (())dealloc {
    env.objc.dealloc_object(this, &mut env.mem)
}
@end

};

// MARK: - Helpers

fn alloc_socket(env: &mut Environment, fd: CFSocketNativeHandle) -> CFSocketRef {
    let class = env.objc.get_known_class("_touchHLE_CFSocket", &mut env.mem);
    env.objc.alloc_object(
        class,
        Box::new(CFSocketHostObject {
            native_handle: fd,
            valid: true,
            ..Default::default()
        }),
        &mut env.mem,
    )
}

// MARK: - Lifecycle

pub fn CFSocketRetain(env: &mut Environment, s: CFSocketRef) -> CFSocketRef {
    if !s.is_null() {
        CFRetain(env, s)
    } else {
        s
    }
}

pub fn CFSocketRelease(env: &mut Environment, s: CFSocketRef) {
    if !s.is_null() {
        CFRelease(env, s);
    }
}

// MARK: - Constructors

fn CFSocketCreate(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    protocol_family: i32,
    socket_type: i32,
    protocol: i32,
    callback_types: CFSocketCallBackType,
    callout: MutVoidPtr,
    context: MutPtr<CFSocketContext>,
) -> CFSocketRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default());
    if !FAKE_SERVER_ENABLED.load(Ordering::Relaxed) {
        log!(
            "CFSocketCreate: family={} type={} protocol={} callbacks={} — stubbed, returning null",
            protocol_family,
            socket_type,
            protocol,
            callback_types
        );
        return nil;
    }
    log!(
        "CFSocketCreate: family={} type={} protocol={} callbacks={} — offline fake socket",
        protocol_family,
        socket_type,
        protocol,
        callback_types
    );
    let info = if context.is_null() {
        MutVoidPtr::null()
    } else {
        let context = env.mem.read(context);
        context.info
    };
    let s = alloc_socket(env, 0x4d50);
    {
        let host = env.objc.borrow_mut::<CFSocketHostObject>(s);
        host.callout = GuestFunction::from_addr_with_thumb_bit(callout.to_bits());
        host.info = info;
        host.callback_types = callback_types;
    }
    s
}

fn CFSocketCreateWithNative(
    env: &mut Environment,
    _allocator: CFAllocatorRef,
    sock: CFSocketNativeHandle,
    callback_types: CFSocketCallBackType,
    _callout: MutVoidPtr,
    _context: MutVoidPtr,
) -> CFSocketRef {
    log!(
        "CFSocketCreateWithNative: fd={} callbacks={} — stubbed",
        sock,
        callback_types
    );
    alloc_socket(env, sock)
}

fn CFSocketCreateWithSocketSignature(
    _env: &mut Environment,
    _allocator: CFAllocatorRef,
    _signature: ConstVoidPtr, // const CFSocketSignature*
    _callback_types: CFSocketCallBackType,
    _callout: MutVoidPtr,
    _context: MutVoidPtr,
) -> CFSocketRef {
    log!("CFSocketCreateWithSocketSignature: stubbed, returning null");
    nil
}

fn CFSocketCreateConnectedToSocketSignature(
    _env: &mut Environment,
    _allocator: CFAllocatorRef,
    _signature: ConstVoidPtr,
    _callback_types: CFSocketCallBackType,
    _callout: MutVoidPtr,
    _context: MutVoidPtr,
    _timeout: f64,
) -> CFSocketRef {
    log!("CFSocketCreateConnectedToSocketSignature: stubbed, returning null");
    nil
}

// MARK: - Native handle

fn CFSocketGetNative(env: &mut Environment, s: CFSocketRef) -> CFSocketNativeHandle {
    if s.is_null() {
        return -1;
    }
    log!(
        "CFSocketGetNative (called from guest lr=0x{:x})",
        env.cpu.regs()[crate::cpu::Cpu::LR]
    );
    env.objc.borrow::<CFSocketHostObject>(s).native_handle
}

// MARK: - Enable / disable callbacks

fn CFSocketEnableCallBacks(
    _env: &mut Environment,
    _s: CFSocketRef,
    _callback_types: CFSocketCallBackType,
) {
    log!("CFSocketEnableCallBacks: stubbed");
}

fn CFSocketDisableCallBacks(
    _env: &mut Environment,
    _s: CFSocketRef,
    _callback_types: CFSocketCallBackType,
) {
    log!("CFSocketDisableCallBacks: stubbed");
}

fn CFSocketSetSocketFlags(_env: &mut Environment, _s: CFSocketRef, _flags: u32) {
    log!("CFSocketSetSocketFlags: stubbed");
}

fn CFSocketGetSocketFlags(_env: &mut Environment, _s: CFSocketRef) -> u32 {
    0
}

// MARK: - Address / data

fn CFSocketCopyAddress(_env: &mut Environment, _s: CFSocketRef) -> CFTypeRef {
    // Returns CFDataRef — return null (no real socket).
    nil
}

fn CFSocketCopyPeerAddress(_env: &mut Environment, _s: CFSocketRef) -> CFTypeRef {
    nil
}

fn CFSocketSetAddress(
    _env: &mut Environment,
    _s: CFSocketRef,
    _address: CFTypeRef, // CFDataRef
) -> CFSocketError {
    log!("CFSocketSetAddress: stubbed, returning error");
    kCFSocketError
}

fn CFSocketConnectToAddress(
    env: &mut Environment,
    s: CFSocketRef,
    address: CFTypeRef, // CFDataRef
    timeout: f64,
) -> CFSocketError {
    if s.is_null() {
        return kCFSocketError;
    }
    let bytes = cfdata_bytes(env, address);
    let target = if bytes.len() >= 8 && bytes[1] == 2 {
        format!(
            "{}.{}.{}.{}:{}",
            bytes[4],
            bytes[5],
            bytes[6],
            bytes[7],
            u16::from_be_bytes([bytes[2], bytes[3]])
        )
    } else {
        format!("{} address bytes: {}", bytes.len(), hex(&bytes))
    };
    log!(
        "CFSocketConnectToAddress: {} timeout={} — offline fake connect succeeds",
        target,
        timeout
    );
    log!(
        "CFSocketConnectToAddress returning success (called from guest lr=0x{:x})",
        env.cpu.regs()[crate::cpu::Cpu::LR]
    );
    env.objc.borrow_mut::<CFSocketHostObject>(s).connected = true;
    // The app (like AsyncSocket) tracks "connected" from the connect callback,
    // so deliver it from the run loop for both blocking and background
    // connects.
    CFRetain(env, s);
    queue_event(PendingEvent::Connect(s.to_bits()));
    kCFSocketSuccess
}

fn CFSocketSendData(
    env: &mut Environment,
    s: CFSocketRef,
    _address: CFTypeRef, // CFDataRef
    data: CFTypeRef,     // CFDataRef
    _timeout: f64,
) -> CFSocketError {
    if s.is_null() {
        return kCFSocketError;
    }
    let sent = cfdata_bytes(env, data);
    log!(
        "CFSocketSendData: {} bytes sent to fake server: {}",
        sent.len(),
        hex(&sent[..sent.len().min(512)])
    );
    for reply in fake_server_replies(&sent) {
        CFRetain(env, s);
        queue_event(PendingEvent::Data(s.to_bits(), reply));
    }
    kCFSocketSuccess
}

// MARK: - Run loop source

fn CFSocketCreateRunLoopSource(
    env: &mut Environment,
    _allocator: CFAllocatorRef,
    _s: CFSocketRef,
    order: i32,
) -> CFRunLoopSourceRef {
    // Socket events are delivered by `deliver_pending` from the run loop, so
    // this source is only a placeholder the app can add and remove.
    log!(
        "CFSocketCreateRunLoopSource (called from guest lr=0x{:x})",
        env.cpu.regs()[crate::cpu::Cpu::LR]
    );
    let class = env
        .objc
        .get_known_class("_touchHLE_CFRunLoopSource", &mut env.mem);
    let host = Box::new(CFRunLoopSourceHostObject {
        order,
        valid: true,
        ..Default::default()
    });
    env.objc.alloc_object(class, host, &mut env.mem)
}

// MARK: - Validity

fn CFSocketIsValid(env: &mut Environment, s: CFSocketRef) -> bool {
    !s.is_null() && env.objc.borrow::<CFSocketHostObject>(s).valid
}

fn CFSocketInvalidate(env: &mut Environment, s: CFSocketRef) {
    if s.is_null() {
        return;
    }
    log!(
        "CFSocketInvalidate (called from guest lr=0x{:x})",
        env.cpu.regs()[crate::cpu::Cpu::LR]
    );
    env.objc.borrow_mut::<CFSocketHostObject>(s).valid = false;
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CFSocketRetain(_)),
    export_c_func!(CFSocketRelease(_)),
    export_c_func!(CFSocketCreate(_, _, _, _, _, _, _)),
    export_c_func!(CFSocketCreateWithNative(_, _, _, _, _)),
    export_c_func!(CFSocketCreateWithSocketSignature(_, _, _, _, _)),
    export_c_func!(CFSocketCreateConnectedToSocketSignature(_, _, _, _, _, _)),
    export_c_func!(CFSocketGetNative(_)),
    export_c_func!(CFSocketEnableCallBacks(_, _)),
    export_c_func!(CFSocketDisableCallBacks(_, _)),
    export_c_func!(CFSocketSetSocketFlags(_, _)),
    export_c_func!(CFSocketGetSocketFlags(_)),
    export_c_func!(CFSocketCopyAddress(_)),
    export_c_func!(CFSocketCopyPeerAddress(_)),
    export_c_func!(CFSocketSetAddress(_, _)),
    export_c_func!(CFSocketConnectToAddress(_, _, _)),
    export_c_func!(CFSocketSendData(_, _, _, _)),
    export_c_func!(CFSocketCreateRunLoopSource(_, _, _)),
    export_c_func!(CFSocketIsValid(_)),
    export_c_func!(CFSocketInvalidate(_)),
];
