//! axn/285 step 0 spike, unsandboxed rerun (round 2). Throwaway; removed before the PR.
//!
//! `Spike v2` under launchd. Environment (all optional):
//! - SPIKE_EARLY=determine|send : before check-in, AEDeterminePermissionToAutomateTarget(Finder,
//!   ask=false), or one AESendMessage to itself.
//! - SPIKE_PORT=0               : never take the port explicitly, no receiver thread.
//! - SPIKE_TRAILER=0            : receive without the audit trailer (control).
//! - SPIKE_LATENCY=1            : self-sent core/getd probes (private and registered reply port)
//!   before and after the opens; the spike answers core/getd itself, so no consent is involved.
//! - SPIKE_BLOCK=1              : during the opens the main thread is blocked in a 60 s self-send.
//!
//! Gates: `<log>.checkin` (check in, take port, start receiver), `<log>.block` (start the blocking
//! send), `<log>.send` (after-open probes).

use std::{ffi::c_void, io::Write, time::Duration};

const SELF_ID: &str = "com.bleugreen.axon.spike285";

#[repr(C, packed(2))]
struct AEDesc {
    t: u32,
    h: *mut c_void,
}
impl AEDesc {
    fn null() -> Self {
        AEDesc { t: 0, h: std::ptr::null_mut() }
    }
}

type Handler = extern "C" fn(*const AEDesc, *mut AEDesc, isize) -> i16;

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn AEInstallEventHandler(class: u32, id: u32, h: Handler, refcon: isize, sys: u8) -> i16;
    fn AEGetRegisteredMachPort() -> u32;
    fn AEProcessMessage(header: *mut c_void) -> i32;
    fn AECreateDesc(t: u32, data: *const c_void, size: isize, out: *mut AEDesc) -> i16;
    fn AECreateAppleEvent(c: u32, i: u32, target: *const AEDesc, rid: i16, tid: i32, out: *mut AEDesc) -> i16;
    fn AESendMessage(ev: *const AEDesc, reply: *mut AEDesc, mode: i32, ticks: std::ffi::c_long) -> i32;
    fn CreateObjSpecifier(class: u32, container: *mut AEDesc, form: u32, key: *mut AEDesc, dispose: u8, out: *mut AEDesc) -> i16;
    fn AEPutParamDesc(ev: *mut AEDesc, kw: u32, d: *const AEDesc) -> i16;
    fn AEPutAttributePtr(ev: *mut AEDesc, kw: u32, t: u32, data: *const c_void, size: isize) -> i16;
    fn AEGetAttributePtr(ev: *const AEDesc, kw: u32, desired: u32, actual: *mut u32, data: *mut c_void, max: isize, size: *mut isize) -> i16;
    fn AEDisposeDesc(d: *mut AEDesc) -> i16;
    fn AEDeterminePermissionToAutomateTarget(target: *const AEDesc, class: u32, id: u32, ask: u8) -> i32;
}
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn GetCurrentProcess(psn: *mut [u32; 2]) -> i16;
}
unsafe extern "C" {
    static mach_task_self_: u32;
    fn mach_port_allocate(task: u32, right: u32, name: *mut u32) -> i32;
    fn mach_port_insert_right(task: u32, name: u32, port: u32, kind: u32) -> i32;
    fn mach_port_mod_refs(task: u32, name: u32, right: u32, delta: i32) -> i32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    fn mach_msg(msg: *mut c_void, option: i32, send: u32, rcv: u32, name: u32, timeout: u32, notify: u32) -> i32;
}

const fn code(b: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*b)
}
fn four(v: u32) -> String {
    String::from_utf8_lossy(&v.to_be_bytes()).into_owned()
}
fn env_on(key: &str, default: bool) -> bool {
    match std::env::var(key).as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => default,
    }
}

fn log_path() -> String {
    std::env::var("SPIKE_LOG").unwrap_or_else(|_| {
        let exe = std::env::current_exe().unwrap_or_default();
        let bundle = exe.ancestors().nth(3).map(|p| p.to_path_buf()).unwrap_or_default();
        bundle.parent().unwrap_or(&bundle).join("spike-unmanaged.log").display().to_string()
    })
}

fn log(m: &str) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(log_path()).unwrap();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let _ = writeln!(
        f,
        "{t} pid {} [{}] {m}",
        std::process::id(),
        std::thread::current().name().unwrap_or("?")
    );
}

fn attribute(ev: *const AEDesc, keyword: &[u8; 4]) -> String {
    let mut value = 0u32;
    let (mut actual, mut size) = (0u32, 0isize);
    let status = unsafe {
        AEGetAttributePtr(ev, code(keyword), code(b"type"), &mut actual, (&raw mut value).cast(), 4, &mut size)
    };
    if status == 0 { four(value) } else { format!("err{status}") }
}

/// Logs every event it is given. For core/getd it answers with a text so self-sends get a reply.
extern "C" fn handler(ev: *const AEDesc, reply: *mut AEDesc, refcon: isize) -> i16 {
    let (class, id) = (attribute(ev, b"evcl"), attribute(ev, b"evid"));
    log(&format!("HANDLER[{}] fired for {class}/{id}", four(refcon as u32)));
    if class == "core" && id == "getd" && !reply.is_null() {
        unsafe {
            let text = "spike";
            let mut desc = AEDesc::null();
            AECreateDesc(code(b"utf8"), text.as_ptr().cast(), text.len() as isize, &mut desc);
            AEPutParamDesc(reply, code(b"----"), &desc);
            AEDisposeDesc(&mut desc);
        }
    }
    0
}

/// `core/getd` of the target's name, waiting up to `seconds` for the reply; logs status and latency.
fn send_probe(label: &str, bundle: &str, private_reply: bool, seconds: i64) {
    unsafe {
        let mut target = AEDesc::null();
        AECreateDesc(code(b"bund"), bundle.as_ptr().cast(), bundle.len() as isize, &mut target);
        let mut ev = AEDesc::null();
        AECreateAppleEvent(code(b"core"), code(b"getd"), &target, -1, 0, &mut ev);
        let mut container = AEDesc::null();
        AECreateDesc(code(b"null"), std::ptr::null(), 0, &mut container);
        let pnam = code(b"pnam");
        let mut key = AEDesc::null();
        AECreateDesc(code(b"type"), (&raw const pnam).cast(), 4, &mut key);
        let mut spec = AEDesc::null();
        CreateObjSpecifier(code(b"prop"), &mut container, code(b"prop"), &mut key, 1, &mut spec);
        AEPutParamDesc(&mut ev, code(b"----"), &spec);
        let mut port = 0u32;
        if private_reply {
            mach_port_allocate(mach_task_self_, 1, &mut port);
            mach_port_insert_right(mach_task_self_, port, port, 20);
            AEPutAttributePtr(&mut ev, code(b"repp"), code(b"port"), (&raw const port).cast(), 4);
        }
        let mut reply = AEDesc::null();
        let started = std::time::Instant::now();
        log(&format!("SEND {label} start"));
        // kAEWaitReply | kAENeverInteract | kAEDontRecord | kAEDoNotPromptForUserConsent
        let status = AESendMessage(&ev, &mut reply, 0x3 | 0x10 | 0x1000 | 0x2_0000, 60 * seconds as std::ffi::c_long);
        log(&format!(
            "SEND {label} to {bundle} reply={}: status {status} reply-type {} ms {}",
            if private_reply { "private" } else { "registered" },
            four(reply.t),
            started.elapsed().as_millis()
        ));
        if private_reply {
            mach_port_mod_refs(mach_task_self_, port, 1, -1);
            mach_port_deallocate(mach_task_self_, port);
        }
        AEDisposeDesc(&mut reply);
        AEDisposeDesc(&mut spec);
        AEDisposeDesc(&mut ev);
        AEDisposeDesc(&mut target);
    }
}

fn latency(label: &str) {
    if env_on("SPIKE_LATENCY", false) {
        for _ in 0..3 {
            send_probe(&format!("{label}-private"), SELF_ID, true, 5);
        }
        for _ in 0..3 {
            send_probe(&format!("{label}-registered"), SELF_ID, false, 5);
        }
    }
}

fn receive_loop(port: u32, trailer: bool) {
    const MACH_RCV_MSG: i32 = 0x2;
    const MACH_RCV_LARGE: i32 = 0x4;
    // MACH_RCV_TRAILER_TYPE(MACH_MSG_TRAILER_FORMAT_0) | MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT)
    const AUDIT_TRAILER: i32 = 3 << 24;
    const TOO_LARGE: i32 = 0x1000_4004;
    let option = MACH_RCV_MSG | MACH_RCV_LARGE | if trailer { AUDIT_TRAILER } else { 0 };
    let mut buf = vec![0u64; 64 * 1024 / 8];
    loop {
        let size = (buf.len() * 8) as u32;
        let r = unsafe { mach_msg(buf.as_mut_ptr().cast(), option, 0, size, port, 0, 0) };
        if r == TOO_LARGE {
            let needed = unsafe { *(buf.as_ptr() as *const u32).add(1) } as usize + 1024;
            log(&format!("too large; growing to {needed}"));
            buf = vec![0u64; needed.div_ceil(8)];
            continue;
        }
        if r != 0 {
            log(&format!("mach_msg error {r:#x}"));
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let words = buf.as_ptr() as *const u32;
        let (bits, msg_size, id) = unsafe { (*words, *words.add(1), *(words.add(5) as *const i32)) };
        let trailer_at = (msg_size as usize).div_ceil(4);
        let (trailer_type, trailer_size) = unsafe { (*words.add(trailer_at), *words.add(trailer_at + 1)) };
        let descriptors = if bits & 0x8000_0000 != 0 { unsafe { *words.add(6) } } else { 0 };
        log(&format!(
            "recv msgh_id {id:#x} bits {bits:#x} size {msg_size} descriptors {descriptors} trailer type {trailer_type} size {trailer_size}"
        ));
        let s = unsafe { AEProcessMessage(buf.as_mut_ptr().cast()) };
        log(&format!("  msgh_id {id:#x}: AEProcessMessage -> {s}"));
    }
}

fn lsappinfo() -> String {
    let out = std::process::Command::new("/usr/bin/lsappinfo")
        .args(["info", "-only", "bundleID", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().replace('\n', " ")
}

fn wait_for(gate: &str) {
    let path = format!("{}.{gate}", log_path());
    while !std::path::Path::new(&path).exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "unmanaged".into());
    log(&format!("start mode={mode} args={:?}", std::env::args().collect::<Vec<_>>()));
    if mode != "v2" {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    for (class, id) in [(b"aevt", b"oapp"), (b"aevt", b"rapp"), (b"core", b"getd"), (b"****", b"****")] {
        let s = unsafe { AEInstallEventHandler(code(class), code(id), handler, code(id) as isize, 0) };
        log(&format!("install {}/{} -> {s}", four(code(class)), four(code(id))));
    }
    match std::env::var("SPIKE_EARLY").unwrap_or_default().as_str() {
        "determine" => unsafe {
            let bundle = "com.apple.finder";
            let mut target = AEDesc::null();
            AECreateDesc(code(b"bund"), bundle.as_ptr().cast(), bundle.len() as isize, &mut target);
            let s = AEDeterminePermissionToAutomateTarget(&target, code(b"****"), code(b"****"), 0);
            log(&format!("EARLY AEDeterminePermissionToAutomateTarget(finder, ask=false) -> {s}"));
            AEDisposeDesc(&mut target);
        },
        "send" => send_probe("early", SELF_ID, false, 3),
        "" => {}
        other => log(&format!("unknown SPIKE_EARLY {other}")),
    }
    log("waiting for check-in gate");
    wait_for("checkin");
    let mut psn = [0u32; 2];
    let r = unsafe { GetCurrentProcess(&mut psn) };
    log(&format!("GetCurrentProcess {r} {psn:?}"));
    std::thread::sleep(Duration::from_millis(300));
    log(&format!("lsappinfo after check-in: {}", lsappinfo()));
    if env_on("SPIKE_PORT", true) {
        let trailer = env_on("SPIKE_TRAILER", true);
        let port = unsafe { AEGetRegisteredMachPort() };
        log(&format!("registered port (after check-in) {port}; audit trailer {trailer}"));
        std::thread::Builder::new()
            .name("ae-receive".into())
            .spawn(move || receive_loop(port, trailer))
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        latency("before-opens");
    } else {
        log("no port, no receiver (SPIKE_PORT=0)");
    }
    std::thread::Builder::new()
        .name("probe".into())
        .spawn(|| {
            wait_for("send");
            latency("after-opens");
            log("probes done");
        })
        .unwrap();
    if env_on("SPIKE_BLOCK", false) {
        wait_for("block");
        log("main thread: blocking self-send for up to 60 s");
        send_probe("main-blocker", SELF_ID, true, 60);
    }
    log("main thread idle");
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
