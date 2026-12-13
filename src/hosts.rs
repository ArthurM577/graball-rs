//! Turns share pages from popular file hosts into real download addresses,
//! the way JDownloader "plugins" or megaloader do.

use crate::util::percent_decode;
use serde_json::Value;
use std::time::Duration;

/// A direct HTTP download, ready for the engine.
#[derive(Clone, Debug)]
pub struct Direct {
    pub url: String,
    pub name: Option<String>,
    pub headers: Vec<(String, String)>,
}

/// Which service a link belongs to, for the label shown in the window.
pub fn service_name(link: &str) -> &'static str {
    let l = link.to_ascii_lowercase();
    if crate::mega::is_mega(&l) {
        "MEGA"
    } else if l.contains("pixeldrain.com") {
        "Pixeldrain"
    } else if l.contains("gofile.io") {
        "Gofile"
    } else if l.contains("mediafire.com") {
        "MediaFire"
    } else if l.contains("drive.google.com") || l.contains("drive.usercontent.google.com") {
        "Google Drive"
    } else if l.contains("dropbox.com") {
        "Dropbox"
    } else if is_video_site(&l) {
        "Video"
    } else {
        "Direct link"
    }
}

/// Sites handled through yt-dlp instead of a plain HTTP download.
pub fn is_video_site(link: &str) -> bool {
    let l = link.to_ascii_lowercase();
    [
        "youtube.com/", "youtu.be/", "kick.com/", "twitch.tv/", "x.com/", "twitter.com/",
        "tiktok.com/", "instagram.com/", "facebook.com/", "fb.watch/", "vimeo.com/",
        "reddit.com/", "streamable.com/", "dailymotion.com/", "soundcloud.com/",
    ]
    .iter()
    .any(|d| l.contains(d))
}

pub fn looks_like_link(s: &str) -> bool {
    let t = s.trim();
    (t.starts_with("http://") || t.starts_with("https://")) && !t.contains(char::is_whitespace) && t.len() > 10
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(30))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36")
        .build()
}

fn segment_after(link: &str, marker: &str) -> Option<String> {
    let i = link.find(marker)? + marker.len();
    let id: String = link[i..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (!id.is_empty()).then_some(id)
}

fn query_param(link: &str, key: &str) -> Option<String> {
    let q = link.split_once('?')?.1.split('#').next()?;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| percent_decode(v))
    })
}

/// Resolves a host page into one or more direct downloads.
/// Plain links come back unchanged.
pub fn resolve(link: &str) -> Result<Vec<Direct>, String> {
    let l = link.to_ascii_lowercase();
    if l.contains("pixeldrain.com") {
        return pixeldrain(link);
    }
    if l.contains("gofile.io") {
        return gofile(link);
    }
    if l.contains("mediafire.com") {
        return mediafire(link);
    }
    if l.contains("drive.google.com") || l.contains("drive.usercontent.google.com") {
        return google_drive(link);
    }
    if l.contains("dropbox.com") {
        return Ok(vec![dropbox(link)]);
    }
    Ok(vec![Direct { url: link.trim().to_string(), name: None, headers: vec![] }])
}

fn pixeldrain(link: &str) -> Result<Vec<Direct>, String> {
    let a = agent();
    if let Some(list) = segment_after(link, "/l/") {
        let v: Value = a
            .get(&format!("https://pixeldrain.com/api/list/{list}"))
            .call()
            .map_err(|e| format!("Pixeldrain didn't answer: {e}"))?
            .into_json()
            .map_err(|_| "unexpected answer from Pixeldrain")?;
        let files = v.get("files").and_then(|f| f.as_array()).ok_or("empty Pixeldrain list")?;
        return Ok(files
            .iter()
            .filter_map(|f| {
                let id = f.get("id")?.as_str()?;
                Some(Direct {
                    url: format!("https://pixeldrain.com/api/file/{id}?download"),
                    name: f.get("name").and_then(|n| n.as_str()).map(str::to_string),
                    headers: vec![],
                })
            })
            .collect());
    }
    let id = segment_after(link, "/u/")
        .or_else(|| segment_after(link, "/api/file/"))
        .ok_or("Pixeldrain link without the file code")?;
    let name = a
        .get(&format!("https://pixeldrain.com/api/file/{id}/info"))
        .call()
        .ok()
        .and_then(|r| r.into_json::<Value>().ok())
        .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string));
    Ok(vec![Direct { url: format!("https://pixeldrain.com/api/file/{id}?download"), name, headers: vec![] }])
}

fn gofile(link: &str) -> Result<Vec<Direct>, String> {
    let a = agent();
    let id = segment_after(link, "/d/").ok_or("Gofile link without the code")?;
    // guest account token
    let acc: Value = a
        .post("https://api.gofile.io/accounts")
        .send_string("")
        .map_err(|e| format!("Gofile didn't answer: {e}"))?
        .into_json()
        .map_err(|_| "unexpected answer from Gofile")?;
    let token = acc
        .pointer("/data/token")
        .and_then(|t| t.as_str())
        .ok_or("Gofile didn't grant access")?
        .to_string();
    // the site's public "website token" lives in its script
    let js = a
        .get("https://gofile.io/dist/js/global.js")
        .call()
        .ok()
        .and_then(|r| r.into_string().ok())
        .unwrap_or_default();
    let wt = find_quoted_after(&js, "wt")
        .or_else(|| find_quoted_after(&js, "websiteToken"))
        .unwrap_or_else(|| "4fd6sg89d7s6".to_string());
    let v: Value = a
        .get(&format!("https://api.gofile.io/contents/{id}?wt={wt}"))
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .map_err(|e| format!("Gofile refused: {e}"))?
        .into_json()
        .map_err(|_| "unexpected answer from Gofile")?;
    if v.get("status").and_then(|s| s.as_str()) != Some("ok") {
        return Err("Gofile didn't open this folder (it may have a password or be deleted)".into());
    }
    let mut out = Vec::new();
    let data = v.get("data").ok_or("Gofile sent no data")?;
    let mut push = |f: &Value| {
        if f.get("type").and_then(|t| t.as_str()) == Some("file") {
            if let Some(url) = f.get("link").and_then(|l| l.as_str()) {
                out.push(Direct {
                    url: url.to_string(),
                    name: f.get("name").and_then(|n| n.as_str()).map(str::to_string),
                    headers: vec![("Cookie".into(), format!("accountToken={token}"))],
                });
            }
        }
    };
    if let Some(children) = data.get("children").and_then(|c| c.as_object()) {
        for f in children.values() {
            push(f);
        }
    } else {
        push(data);
    }
    if out.is_empty() {
        return Err("nothing to download in this Gofile link".into());
    }
    Ok(out)
}

fn find_quoted_after(text: &str, key: &str) -> Option<String> {
    for pat in [format!("{key}:"), format!("{key} ="), format!("{key}="), format!("\"{key}\":")] {
        if let Some(i) = text.find(&pat) {
            let rest = text[i + pat.len()..].trim_start();
            let q = rest.chars().next()?;
            if q == '"' || q == '\'' {
                let body = &rest[1..];
                let end = body.find(q)?;
                let val = &body[..end];
                if !val.is_empty() && val.len() < 64 {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn mediafire(link: &str) -> Result<Vec<Direct>, String> {
    let html = agent()
        .get(link.trim())
        .call()
        .map_err(|e| format!("MediaFire didn't answer: {e}"))?
        .into_string()
        .map_err(|_| "unreadable MediaFire page")?;
    let start = html
        .find("https://download")
        .ok_or("couldn't find MediaFire's download button (file removed?)")?;
    let rest = &html[start..];
    let end = rest.find(['"', '\'']).unwrap_or(rest.len());
    let url = rest[..end].replace("&amp;", "&");
    Ok(vec![Direct { url, name: None, headers: vec![] }])
}

fn google_drive(link: &str) -> Result<Vec<Direct>, String> {
    if link.contains("/folders/") {
        return Err("Google Drive folders aren't supported yet. Open the folder and copy each file's link".into());
    }
    let id = segment_after(link, "/file/d/")
        .or_else(|| query_param(link, "id"))
        .ok_or("Google Drive link without the file code")?;
    Ok(vec![Direct {
        url: format!("https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t"),
        name: None,
        headers: vec![],
    }])
}

fn dropbox(link: &str) -> Direct {
    let mut url = link.trim().replace("dl=0", "dl=1");
    if !url.contains("dl=1") {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str("dl=1");
    }
    Direct { url, name: None, headers: vec![] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_services() {
        assert_eq!(service_name("https://pixeldrain.com/u/abc"), "Pixeldrain");
        assert_eq!(service_name("https://kick.com/x/clips/clip_1"), "Video");
        assert_eq!(service_name("https://mega.nz/file/x#y"), "MEGA");
        assert_eq!(service_name("https://example.com/a.zip"), "Direct link");
    }

    #[test]
    fn rewrites_simple_hosts() {
        let d = dropbox("https://www.dropbox.com/s/abc/file.zip?dl=0");
        assert!(d.url.ends_with("dl=1"));
        let g = google_drive("https://drive.google.com/file/d/1AbC_x-9/view?usp=sharing").unwrap();
        assert!(g[0].url.contains("id=1AbC_x-9"));
        assert_eq!(find_quoted_after("appdata.wt = \"abc123\";", "wt").as_deref(), Some("abc123"));
    }
}
