// Check the same FFI entry points Swift uses, with no working Iroh host or LAN hint.
use super::*;
use openuu_core::ffi::*;
use std::{
    ffi::{c_char, c_void, CStr, CString},
    sync::mpsc,
};

extern "C" fn callback(ctx: *mut c_void, msg: *const c_char) {
    unsafe {
        let tx = &*ctx.cast::<mpsc::Sender<String>>();
        let _ = tx.send(CStr::from_ptr(msg).to_string_lossy().into_owned());
    }
}

pub fn check(mut id: DeviceIdentity, args: &[String]) -> Result<()> {
    id.set_wan_config(id.wan_config.clone())?;
    let (tx, rx) = mpsc::channel::<String>();
    // One short-lived process per role. Callbacks may outlive runtime teardown.
    let ctx = Box::into_raw(Box::new(tx)).cast();
    let wait = |prefix: &str| -> Result<String> {
        let start = Instant::now();
        loop {
            let s = rx.recv_timeout(Duration::from_secs(25).saturating_sub(start.elapsed()))?;
            if s.starts_with(prefix) {
                return Ok(s);
            }
            if s.contains("tsnet unavailable") || s.contains("connect failed") {
                return Err(s.into());
            }
        }
    };
    unsafe {
        let rt = openuu_runtime_create_with_dir(c"lab".as_ptr(), c"/state/device".as_ptr());
        assert!(!rt.is_null());
        if args[1] == "smart-host" {
            let mut pin = [0 as c_char; 16];
            pin[..6].copy_from_slice(&b"123456".map(|b| b as c_char));
            let port = openuu_start_host(
                rt,
                0,
                pin.as_mut_ptr(),
                pin.len(),
                Some(callback),
                None,
                Some(callback),
                ctx,
            );
            assert_ne!(port, 0);
            wait("OpenUU tsnet: ")?;
            let ticket = OpenUUTicket {
                v: 1,
                endpoint_id: id.endpoint_id_str(),
                device_id: id.device_id,
                device_name: id.device_name,
                device_code: id.device_code,
                relay_urls: vec![id.wan_config.relay_url],
                direct_addrs: vec![],
                lan_quic_port: port,
                cert_fingerprint: id.cert_fingerprint,
            };
            println!("{}", ticket.encode()?);
            io::stdout().flush()?;
            assert!(wait("{\"type\":\"mouse\"")?.contains("\"window_id\":777"));
            openuu_stop_host(rt);
        } else {
            let target = CString::new(args[2].as_str())?;
            assert_eq!(
                openuu_connect_smart(
                    rt,
                    target.as_ptr(),
                    0,
                    c"123456".as_ptr(),
                    None,
                    None,
                    Some(callback),
                    ctx
                ),
                0
            );
            let connected = wait("connected to host:")?;
            assert!(connected.contains("Tailscale"), "{connected}");
            eprintln!("{connected}");
            assert_eq!(openuu_send_mouse_event(rt, 777, 2., 3., 1, 0, 1, 0), 0);
            wait("disconnected from host")?;
        }
        openuu_runtime_destroy(rt);
    }
    Ok(())
}
