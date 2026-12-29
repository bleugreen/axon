//! Temporary: prints what real password controls return, then fails so the output is shown.

use super::*;
use std::{
    io::{BufRead, BufReader},
    process::{Command as Process, Stdio},
};
use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, FindWindowExW, GetMessageW, GetWindowTextW, MSG,
            PostThreadMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_QUIT, WS_CHILD,
            WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        },
    },
    core::w,
};

const ES_PASSWORD: u32 = 0x20;

fn report(state: &mut UiaState, what: &str, hwnd: isize) -> usize {
    println!("== {what}: hwnd {hwnd:#x}");
    state.elements.clear();
    let cache = state.capture_cache_request().unwrap();
    let root = match unsafe {
        state
            .automation
            .ElementFromHandleBuildCache(HWND(hwnd as *mut c_void), &cache)
    } {
        Ok(root) => root,
        Err(error) => {
            println!("ElementFromHandle: {error:?}");
            return 0;
        }
    };
    let mut count = 0;
    let node = match state.capture_node(&root, &cache, 0, MAX_DEPTH, &mut count) {
        Ok(node) => node,
        Err(error) => {
            println!("capture_node: {error:?}");
            return 0;
        }
    };
    let mut nodes = vec![];
    fn collect<'a>(node: &'a Node, out: &mut Vec<&'a Node>) {
        out.push(node);
        for child in &node.children {
            collect(child, out);
        }
    }
    collect(&node, &mut nodes);
    println!("{} elements", nodes.len());
    let mut edits = 0;
    for (node, element) in nodes.iter().zip(&state.elements) {
        let is_password = unsafe { element.CurrentIsPassword() }.map(bool::from);
        if what.starts_with("Win32") {
            println!(
                "  role={} type={:?} class={:?} framework={:?} provider={:?} IsPassword={is_password:?} value={:?}",
                node.role,
                unsafe { element.CurrentControlType() },
                unsafe { element.CurrentClassName() },
                unsafe { element.CurrentFrameworkId() },
                unsafe { element.CurrentProviderDescription() },
                node.value
            );
        }
        if node.role != "Edit" && !matches!(is_password, Ok(true)) {
            continue;
        }
        edits += 1;
        let live =
            unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
                .and_then(|pattern| unsafe { pattern.CurrentValue() })
                .map(|value| value.to_string());
        println!(
            "role={} IsPassword={is_password:?} name={:?} captured value={:?} live value={live:?}",
            node.role, node.name, node.value
        );
    }
    edits
}

#[test]
fn what_password_controls_return() {
    let mut state = UiaState::new(|_| {}).unwrap();

    let (tx, rx) = mpsc::channel();
    let window = thread::spawn(move || unsafe {
        let top = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("#32770"),
            w!("axn316win32"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            0,
            0,
            300,
            200,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        for (style, y) in [(ES_PASSWORD, 0), (0, 40)] {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!("plainzebra"),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                0,
                y,
                200,
                30,
                Some(top),
                None,
                None,
                None,
            )
            .unwrap();
        }
        tx.send((top.0 as isize, GetCurrentThreadId())).unwrap();
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            DispatchMessageW(&message);
        }
    });
    let (hwnd, window_thread) = rx.recv().unwrap();
    report(&mut state, "Win32 EDIT (ES_PASSWORD, then ordinary)", hwnd);
    unsafe { PostThreadMessageW(window_thread, WM_QUIT, WPARAM(0), LPARAM(0)) }.unwrap();
    window.join().unwrap();

    // The same two controls, hosted by Windows Forms, whose text boxes are Win32 edits.
    let script = "Add-Type -AssemblyName System.Windows.Forms; \
        $f = New-Object Windows.Forms.Form; $f.Text = 'axn316forms'; \
        $p = New-Object Windows.Forms.TextBox; $p.UseSystemPasswordChar = $true; $p.Text = 'plainzebra'; \
        $t = New-Object Windows.Forms.TextBox; $t.Text = 'plainzebra'; $t.Top = 40; \
        $f.Controls.Add($p); $f.Controls.Add($t); $f.Show(); \
        [Console]::Out.WriteLine(\"hwnd=$($f.Handle.ToInt64())\"); [Console]::Out.Flush(); \
        [Windows.Forms.Application]::Run($f)";
    let mut child = Process::new("powershell.exe")
        .args(["-NoProfile", "-STA", "-Command", script])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let hwnd = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.trim().strip_prefix("hwnd=")?.parse::<isize>().ok());
    if let Some(hwnd) = hwnd {
        report(&mut state, "Win32 through Windows Forms", hwnd);
    }
    let _ = child.kill();
    let _ = child.wait();

    for (shell, what) in [
        ("powershell.exe", "WPF on .NET Framework"),
        ("pwsh.exe", "WPF on .NET"),
    ] {
        let script = "Add-Type -AssemblyName PresentationFramework; \
            $w = New-Object Windows.Window; $w.Title = 'axn316wpf'; $w.Width = 300; $w.Height = 200; \
            $s = New-Object Windows.Controls.StackPanel; $w.Content = $s; \
            $p = New-Object Windows.Controls.PasswordBox; $p.Password = 'plainzebra'; \
            $t = New-Object Windows.Controls.TextBox; $t.Text = 'plainzebra'; \
            [void]$s.Children.Add($p); [void]$s.Children.Add($t); $w.Show(); \
            $h = (New-Object Windows.Interop.WindowInteropHelper $w).Handle.ToInt64(); \
            [Console]::Out.WriteLine(\"hwnd=$h\"); [Console]::Out.Flush(); \
            [Windows.Threading.Dispatcher]::Run()";
        let mut child = match Process::new(shell)
            .args(["-NoProfile", "-STA", "-Command", script])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                println!("== {what}: {error}");
                continue;
            }
        };
        let hwnd = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.trim().strip_prefix("hwnd=")?.parse::<isize>().ok());
        match hwnd {
            Some(hwnd) => {
                report(&mut state, what, hwnd);
            }
            None => println!("== {what}: no window"),
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    let directory = std::env::temp_dir().join(format!("axn316-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let page = directory.join("page.html");
    std::fs::write(
        &page,
        "<title>axn316edge</title><input type=password aria-label=Entry value=plainzebra>\
         <input type=text aria-label=Control value=plainzebra>",
    )
    .unwrap();
    let edge = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
    match Process::new(edge)
        .arg(format!(
            "--user-data-dir={}",
            directory.join("profile").display()
        ))
        .args([
            "--no-first-run",
            "--disable-gpu",
            "--force-renderer-accessibility",
        ])
        .arg(format!(
            "--app=file:///{}",
            page.display().to_string().replace('\\', "/")
        ))
        .spawn()
    {
        Err(error) => println!("== Edge: {error}"),
        Ok(mut child) => {
            let started = Instant::now();
            let mut found = 0;
            while found < 2 && started.elapsed() < Duration::from_secs(40) {
                thread::sleep(Duration::from_secs(2));
                let mut after = None;
                while let Ok(window) =
                    unsafe { FindWindowExW(None, after, w!("Chrome_WidgetWin_1"), None) }
                {
                    after = Some(window);
                    let mut title = [0u16; 128];
                    let length = unsafe { GetWindowTextW(window, &mut title) } as usize;
                    if String::from_utf16_lossy(&title[..length]).contains("axn316edge") {
                        found = report(&mut state, "Edge", window.0 as isize);
                    }
                }
            }
            println!("Edge fields found: {found}");
            let _ = Process::new("taskkill")
                .args(["/T", "/F", "/PID", &child.id().to_string()])
                .status();
            let _ = child.wait();
        }
    }
    thread::sleep(Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&directory);

    panic!("measurement complete; this test fails so that its output is shown");
}
