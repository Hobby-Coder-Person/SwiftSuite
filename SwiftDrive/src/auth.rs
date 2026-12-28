//! Sign-in with the user's own app registration: the browser flow for desktop apps (PKCE).
//! The refresh token is encrypted for this Windows user.
use crate::graph::{Error, Res, esc};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Security::Cryptography::*;

const LOGIN: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0";
const SCOPE: &str = "offline_access Files.ReadWrite";

fn file() -> PathBuf {
    crate::data_dir().join("signin.bin")
}

fn dpapi(d: &[u8], seal: bool) -> Option<Vec<u8>> {
    let i = CRYPT_INTEGER_BLOB { cbData: d.len() as u32, pbData: d.as_ptr() as _ };
    let mut o = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if seal {
            CryptProtectData(&i, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut o).ok()?;
        } else {
            CryptUnprotectData(&i, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut o).ok()?;
        }
        let v = std::slice::from_raw_parts(o.pbData, o.cbData as usize).to_vec();
        windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(o.pbData as _)));
        Some(v)
    }
}

fn save(client: &str, refresh: &str) -> Res<()> {
    let v = dpapi(format!("{client}\n{refresh}").as_bytes(), true)
        .ok_or(Error::Local("Windows could not encrypt the sign-in".into()))?;
    let t = file().with_extension("new");
    std::fs::write(&t, v)?;
    Ok(std::fs::rename(t, file())?)
}
fn load() -> Option<(String, String)> {
    let s = String::from_utf8(dpapi(&std::fs::read(file()).ok()?, false)?).ok()?;
    s.split_once('\n').map(|(a, b)| (a.into(), b.into()))
}

fn ask(form: &str) -> Res<(String, Option<String>, u64)> {
    let a: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    let mut r = a
        .post(format!("{LOGIN}/token"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(form)
        .map_err(|e| Error::Net(e.to_string()))?;
    let t = r.body_mut().read_to_string().map_err(|e| Error::Net(e.to_string()))?;
    let v: serde_json::Value = serde_json::from_str(&t).map_err(|e| Error::Net(e.to_string()))?;
    match v["access_token"].as_str() {
        Some(a) => {
            Ok((a.into(), v["refresh_token"].as_str().map(Into::into), v["expires_in"].as_u64().unwrap_or(3000)))
        }
        None if r.status().is_server_error() => Err(Error::Net(r.status().to_string())),
        None => {
            Err(Error::Auth(v["error_description"].as_str().unwrap_or("refused").lines().next().unwrap_or("").into()))
        }
    }
}

/// Access tokens, renewed as needed.
pub fn source() -> Box<dyn Fn(bool) -> Res<String> + Send + Sync> {
    let cur: Mutex<Option<(String, Instant)>> = Mutex::new(None);
    Box::new(move |fresh| {
        let mut g = cur.lock().unwrap();
        // After a 401 only renew a token that is not brand new: other threads may just have done it.
        if let Some((t, until)) = &*g
            && Instant::now() < *until
            && !(fresh && until.duration_since(Instant::now()) < Duration::from_secs(3000))
        {
            return Ok(t.clone());
        }
        let (client, refresh) = load().ok_or(Error::Auth("run \"swiftdrive login\" first".into()))?;
        let (t, new, secs) = ask(&format!(
            "client_id={}&grant_type=refresh_token&scope={}&refresh_token={}",
            esc(&client),
            esc(SCOPE),
            esc(&refresh)
        ))?;
        if let Some(n) = new {
            save(&client, &n)?
        }
        *g = Some((t.clone(), Instant::now() + Duration::from_secs(secs.saturating_sub(300))));
        Ok(t)
    })
}

fn random() -> String {
    let mut b = [0u8; 32];
    unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok().expect("random numbers") };
    url64(&b)
}
fn url64(b: &[u8]) -> String {
    crate::hash::b64(b).replace('+', "-").replace('/', "_").replace('=', "")
}

/// Opens the browser and waits for Microsoft to send the user back to us.
pub fn login(client: &str) -> Res<()> {
    use sha2::Digest;
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    let back = format!("http://localhost:{}", l.local_addr()?.port());
    let (verifier, state) = (random(), random());
    let url = format!(
        "{LOGIN}/authorize?client_id={}&response_type=code&redirect_uri={}&scope={}&state={state}&code_challenge={}&code_challenge_method=S256&prompt=select_account",
        esc(client),
        esc(&back),
        esc(SCOPE),
        url64(&sha2::Sha256::digest(verifier.as_bytes()))
    );
    println!("Opening the browser to sign in. If nothing opens, go to:\n{url}");
    crate::shell::open(&url);
    l.set_nonblocking(true)?;
    let end = Instant::now() + Duration::from_secs(300);
    while Instant::now() < end {
        let Ok((mut s, _)) = l.accept() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        s.set_nonblocking(false)?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut b = [0u8; 8192];
        let n = s.read(&mut b).unwrap_or(0);
        let head = String::from_utf8_lossy(&b[..n]).into_owned();
        let q = head.split_whitespace().nth(1).and_then(|p| p.split_once('?')).map_or("", |x| x.1).to_owned();
        let get = |k: &str| q.split('&').find_map(|p| p.strip_prefix(k)?.strip_prefix('=').map(str::to_owned));
        let ours = get("state").as_deref() == Some(&state);
        let msg = if ours && get("code").is_some() {
            "Signed in. You can close this page."
        } else {
            "Sign-in did not finish."
        };
        let _ = write!(
            s,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{msg}",
            msg.len()
        );
        if !ours {
            continue;
        }
        let code = get("code").ok_or(Error::Auth(get("error").unwrap_or_default()))?;
        // The code is passed on exactly as it came, still encoded.
        let (_, refresh, _) = ask(&format!(
            "client_id={}&grant_type=authorization_code&code={code}&redirect_uri={}&code_verifier={verifier}&scope={}",
            esc(client),
            esc(&back),
            esc(SCOPE)
        ))?;
        return save(
            client,
            &refresh.ok_or(Error::Auth("no refresh token; is the app set up for desktop use?".into()))?,
        );
    }
    Err(Error::Auth("nobody signed in within five minutes".into()))
}
pub fn signed_in() -> bool {
    load().is_some()
}
pub fn logout() {
    let _ = std::fs::remove_file(file());
}
