//! Entry points for the Android app (class dev.androscreen.client.Punch).
//!
//! `connect(token, timeoutMs)` punches through to the PC and returns a port
//! on 127.0.0.1 that leads there; the app then opens its usual TLS
//! connection to that port. On failure it returns -1 and `lastError()` says
//! why.

use std::net::TcpListener;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use jni::objects::{JClass, JString};
use jni::sys::{jint, jstring};
use jni::JNIEnv;

use crate::rendezvous::Rendezvous;

static DHT: OnceLock<Mutex<Option<Arc<Rendezvous>>>> = OnceLock::new();
static LAST_ERROR: Mutex<String> = Mutex::new(String::new());

/// The DHT client is kept between attempts: joining takes a few seconds.
fn dht() -> anyhow::Result<Arc<Rendezvous>> {
    let mut g = DHT.get_or_init(|| Mutex::new(None)).lock().unwrap();
    if let Some(r) = g.as_ref() {
        return Ok(r.clone());
    }
    let r = Arc::new(Rendezvous::public()?);
    *g = Some(r.clone());
    Ok(r)
}

fn connect(token: &str, timeout: Duration) -> anyhow::Result<u16> {
    #[cfg(target_os = "android")]
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("AndroScreenPunch"),
    );
    let rv = dht()?;
    let t = crate::tablet::connect(&rv, token, timeout)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    std::thread::spawn(move || {
        // The app connects right away; give up after 20 s.
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            match listener.accept() {
                Ok((s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let hub = t.hub.clone();
                    let _ = crate::bridge(t.conn, t.incoming, s, hub);
                    return;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        t.conn.close();
    });
    Ok(port)
}

#[no_mangle]
pub extern "system" fn Java_dev_androscreen_client_Punch_connect<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    token: JString<'l>,
    timeout_ms: jint,
) -> jint {
    let token: String = match env.get_string(&token) {
        Ok(s) => s.into(),
        Err(_) => return -1,
    };
    let timeout = Duration::from_millis(timeout_ms.max(5000) as u64);
    match connect(&token, timeout) {
        Ok(port) => port as jint,
        Err(e) => {
            *LAST_ERROR.lock().unwrap() = format!("{e:#}");
            -1
        }
    }
}

/// Joins the relay and offers it as a port on 127.0.0.1, like `connect`.
fn relay(url: &str, token: &str) -> anyhow::Result<u16> {
    let ws = crate::relay::join(url, token)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            match listener.accept() {
                Ok((s, _)) => {
                    let _ = s.set_nonblocking(false);
                    crate::relay::bridge(ws, s);
                    return;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    });
    Ok(port)
}

#[no_mangle]
pub extern "system" fn Java_dev_androscreen_client_Punch_relay<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    url: JString<'l>,
    token: JString<'l>,
) -> jint {
    let (Ok(url), Ok(token)) = (env.get_string(&url), env.get_string(&token)) else {
        return -1;
    };
    let (url, token): (String, String) = (url.into(), token.into());
    match relay(&url, &token) {
        Ok(port) => port as jint,
        Err(e) => {
            *LAST_ERROR.lock().unwrap() = format!("{e:#}");
            -1
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_androscreen_client_Punch_lastError<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
) -> jstring {
    let msg = LAST_ERROR.lock().unwrap().clone();
    env.new_string(msg)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}
