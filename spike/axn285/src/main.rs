//! axn/285 step 0 spike, unsandboxed rerun. Throwaway; removed before the PR.
//!
//! `Spike v2`: installs log-only aevt/oapp and aevt/rapp handlers, waits for `<log>.checkin`,
//! checks in with LaunchServices (GetCurrentProcess), then takes the registered Apple event port
//! and receives on a dedicated thread with AEProcessMessage. Every waiting send is measured both
//! with a private keyReplyPortAttr and with the default (registered-port) reply.

use std::{ffi::c_void, io::Write, time::Duration};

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

fn log_path() -> String {
    std::env::var("SPIKE_LOG").unwrap_or_else(|_| {
        // A process LaunchServices launched has no SPIKE_LOG; log beside the bundle.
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

extern "C" fn handler(_ev: *const AEDesc, _reply: *mut AEDesc, refcon: isize) -> i16 {
    log(&format!("HANDLER fired for aevt/{}", four(refcon as u32)));
    0
}

/// `core/getd` of the target's name, waiting for the reply; logs status and latency.
fn send_probe(label: &str, bundle: &str, private_reply: bool) {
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
        // kAEWaitReply | kAENeverInteract | kAEDontRecord | kAEDoNotPromptForUserConsent
        let status = AESendMessage(&ev, &mut reply, 0x3 | 0x10 | 0x1000 | 0x2_0000, 60 * 10);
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

fn probes(label: &str) {
    for bundle in std::env::var("SPIKE_SEND_TO").unwrap_or_default().split(',').filter(|b| !b.is_empty()) {
        send_probe(label, bundle, true);
        send_probe(label, bundle, false);
    }
}

fn receive_loop(port: u32) {
    const RCV: i32 = 0x2 | 0x4; // MACH_RCV_MSG | MACH_RCV_LARGE
    const TOO_LARGE: i32 = 0x1000_4004;
    let mut buf = vec![0u64; 1024];
    loop {
        let size = (buf.len() * 8) as u32;
        let r = unsafe { mach_msg(buf.as_mut_ptr().cast(), RCV, 0, size, port, 0, 0) };
        if r == TOO_LARGE {
            let needed = unsafe { *(buf.as_ptr() as *const u32).add(1) } as usize + 256;
            buf = vec![0u64; needed.div_ceil(8)];
            continue;
        }
        if r != 0 {
            log(&format!("mach_msg error {r:#x}"));
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let id = unsafe { *(buf.as_ptr() as *const i32).add(5) };
        let s = unsafe { AEProcessMessage(buf.as_mut_ptr().cast()) };
        log(&format!("received msgh_id {id:#x}; AEProcessMessage -> {s}"));
    }
}

fn lsappinfo() -> String {
    let out = std::process::Command::new("/usr/bin/lsappinfo")
        .args(["info", "-only", "bundleID", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().replace('\n', " ")
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "unmanaged".into());
    log(&format!("start mode={mode} args={:?}", std::env::args().collect::<Vec<_>>()));
    if mode != "v2" {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    for id in [b"oapp", b"rapp"] {
        let s = unsafe { AEInstallEventHandler(code(b"aevt"), code(id), handler, code(id) as isize, 0) };
        log(&format!("install {} -> {s}", four(code(id))));
    }
    // What the production daemon may do before its first screenshot check-in.
    match std::env::var("SPIKE_EARLY").unwrap_or_default().as_str() {
        "determine" => unsafe {
            let bundle = "com.apple.finder";
            let mut target = AEDesc::null();
            AECreateDesc(code(b"bund"), bundle.as_ptr().cast(), bundle.len() as isize, &mut target);
            let s = AEDeterminePermissionToAutomateTarget(&target, code(b"****"), code(b"****"), 0);
            log(&format!("EARLY AEDeterminePermissionToAutomateTarget(finder) -> {s}"));
            AEDisposeDesc(&mut target);
        },
        "send" => send_probe("early", "com.apple.finder", false),
        "" => {}
        other => log(&format!("unknown SPIKE_EARLY {other}")),
    }
    let gate = format!("{}.checkin", log_path());
    log("waiting for check-in gate");
    while !std::path::Path::new(&gate).exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut psn = [0u32; 2];
    let r = unsafe { GetCurrentProcess(&mut psn) };
    log(&format!("GetCurrentProcess {r} {psn:?}"));
    std::thread::sleep(Duration::from_millis(300));
    log(&format!("lsappinfo after check-in: {}", lsappinfo()));
    if std::env::var("SPIKE_PORT").as_deref() != Ok("0") {
        let port = unsafe { AEGetRegisteredMachPort() };
        log(&format!("registered port (after check-in) {port}"));
        std::thread::Builder::new()
            .name("ae-receive".into())
            .spawn(move || receive_loop(port))
            .unwrap();
        probes("before-opens");
    } else {
        log("no port, no receiver (SPIKE_PORT=0)");
    }
    let send = format!("{}.send", log_path());
    std::thread::Builder::new()
        .name("probe".into())
        .spawn(move || {
            while !std::path::Path::new(&send).exists() {
                std::thread::sleep(Duration::from_millis(100));
            }
            if std::env::var("SPIKE_PORT").as_deref() != Ok("0") {
                probes("after-opens");
            }
        })
        .unwrap();
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
