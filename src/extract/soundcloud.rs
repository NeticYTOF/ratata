use crate::error::RatataError;
use crate::http::{browser_headers, get_text};
use crate::model::{Media, MediaFormat, MediaKind};
use anyhow::Result;
use regex::Regex;
use reqwest::Client;
use serde_json::Value;
use url::Url;

pub async fn extract(url: &Url, client: &Client) -> Result<Media> {
    let headers = browser_headers("https://soundcloud.com/");
    let page = get_text(client, url.as_str(), &headers).await?;
    let mut candidates = find_client_ids(&page);
    let discovered = candidates.is_empty();
    if discovered {
        candidates = discover_client_ids(client).await;
    }
    let encoded =
        percent_encoding::utf8_percent_encode(url.as_str(), percent_encoding::NON_ALPHANUMERIC)
            .to_string();
    if !candidates.is_empty()
        && let Some(media) =
            try_candidates(client, &encoded, url, &headers, &candidates, &candidates).await
    {
        return Ok(media);
    }
    if !discovered {
        let extra: Vec<String> = discover_client_ids(client)
            .await
            .into_iter()
            .filter(|id| !candidates.contains(id))
            .collect();
        if !extra.is_empty() {
            let mut all = extra.clone();
            all.extend(candidates.iter().cloned());
            if let Some(media) =
                try_candidates(client, &encoded, url, &headers, &extra, &all).await
            {
                return Ok(media);
            }
            candidates.extend(extra);
        }
    }

    let hydration = Regex::new(r"(?s)window\.__sc_hydration\s*=\s*(\[.*?\])")
        .ok()
        .and_then(|r| r.captures(&page))
        .and_then(|c| serde_json::from_str::<Value>(&c[1]).ok());
    if let Some(state) = hydration
        && let Some(media) = parse_hydration(&state, url, candidates.first().map(String::as_str))
        && let Ok(media) = resolve_streams(client, media, &headers, &candidates).await
    {
        return Ok(media);
    }
    let document = scraper::Html::parse_document(&page);
    let selector =
        scraper::Selector::parse("meta[property=\"og:audio\"]").expect("static selector");
    if let Some(address) = document
        .select(&selector)
        .next()
        .and_then(|e| e.value().attr("content"))
    {
        let mut media = Media::new("SoundCloud", url.to_string(), "SoundCloud track");
        media.add(MediaFormat::new("audio", address, MediaKind::Audio));
        return Ok(media);
    }
    Err(RatataError::Extraction("SoundCloud stream not found".into()).into())
}

fn find_client_ids(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for pattern in [
        r#""client_id":"([^"]+)""#,
        r#"client_id\s*:\s*['"]([0-9a-zA-Z]{20,})['"]"#,
        r#"client_id\s*=\s*['"]([0-9a-zA-Z]{20,})['"]"#,
        r#"client_id=([a-zA-Z0-9]{20,})"#,
    ] {
        if let Ok(regex) = Regex::new(pattern) {
            for capture in regex.captures_iter(text) {
                let id = capture[1].to_owned();
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

async fn try_candidates(
    client: &Client,
    encoded: &str,
    url: &Url,
    headers: &[(String, String)],
    ids: &[String],
    all: &[String],
) -> Option<Media> {
    for id in ids {
        let mut resolved = None;
        for endpoint in [
            format!("https://api-v2.soundcloud.com/resolve?url={encoded}&client_id={id}"),
            format!("https://api-v2.soundcloud.com/resolve.json?url={encoded}&client_id={id}"),
        ] {
            if let Ok(info) = crate::http::get_json(client, &endpoint, headers).await {
                resolved = Some(info);
                break;
            }
        }
        if let Some(info) = resolved {
            let mut item = info.clone();
            item["hydratable"] = serde_json::json!("track");
            if let Some(media) = parse_hydration(&Value::Array(vec![item]), url, Some(id))
                && let Ok(media) = resolve_streams(client, media, headers, all).await
            {
                return Some(media);
            }
        }
    }
    None
}

fn swap_client_id(url: &str, id: &str) -> String {
    if let Ok(regex) = Regex::new(r"([?&])client_id=[^&]*")
        && regex.is_match(url)
    {
        return regex
            .replace(url, format!("${{1}}client_id={id}").as_str())
            .to_string();
    }
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}client_id={id}")
}

async fn discover_client_ids(client: &Client) -> Vec<String> {
    let headers = browser_headers("https://soundcloud.com/");
    let mut ids: Vec<String> = Vec::new();
    let Ok(home) = get_text(client, "https://soundcloud.com/", &headers).await else {
        return ids;
    };
    ids.extend(find_client_ids(&home));
    let document = scraper::Html::parse_document(&home);
    let Ok(selector) = scraper::Selector::parse("script[src]") else {
        return ids;
    };
    let mut bundles: Vec<String> = document
        .select(&selector)
        .filter_map(|element| element.value().attr("src").map(str::to_owned))
        .collect();
    if let Ok(regex) = Regex::new(r#"(?:https:)?//[a-zA-Z0-9.-]*sndcdn\.com/[^"\s<>]+\.js"#) {
        for capture in regex.captures_iter(&home) {
            if let Some(value) = capture.get(0) {
                bundles.push(format!(
                    "https:{}",
                    value.as_str().trim_start_matches("https:")
                ));
            }
        }
    }
    for src in bundles.into_iter().take(24) {
        let absolute = if src.starts_with("http") {
            src
        } else if src.starts_with("//") {
            format!("https:{src}")
        } else {
            format!("https://soundcloud.com{src}")
        };
        if let Ok(script) = get_text(client, &absolute, &headers).await {
            for id in find_client_ids(&script) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            if ids.len() >= 4 {
                break;
            }
        }
    }
    ids
}

async fn resolve_streams(
    client: &Client,

    mut media: Media,

    headers: &[(String, String)],

    candidates: &[String],
) -> Result<Media> {
    for format in &mut media.formats {
        if !format.url.contains("api-v2.soundcloud.com") {
            continue;
        }
        let mut attempts: Vec<String> = vec![format.url.clone()];
        for id in candidates {
            let swapped = swap_client_id(&format.url, id);
            if !attempts.contains(&swapped) {
                attempts.push(swapped);
            }
        }
        for attempt in attempts {
            if let Ok(stream) = crate::http::get_json(client, &attempt, headers).await
                && let Some(address) = stream["url"].as_str()
            {
                format.url = address.to_owned();
                break;
            }
        }
    }
    media
        .formats
        .retain(|format| !format.url.contains("api-v2.soundcloud.com"));
    if media.formats.is_empty() {
        return Err(RatataError::Extraction(
            "SoundCloud stream authorization failed for every known client id".into(),
        )
        .into());
    }
    Ok(media)
}

fn parse_hydration(state: &Value, url: &Url, client_id: Option<&str>) -> Option<Media> {
    let mut track = None;
    let mut user = None;
    if let Some(items) = state.as_array() {
        for item in items {
            match item["hydratable"].as_str().unwrap_or_default() {
                "track" if track.is_none() => track = Some(item),
                "user" if user.is_none() => user = Some(item),
                _ => {}
            }
        }
    }
    let track = track?;
    let mut media = Media::new(
        "SoundCloud",
        url.to_string(),
        track["title"]
            .as_str()
            .unwrap_or("SoundCloud track")
            .chars()
            .take(140)
            .collect::<String>(),
    );
    media.id = track["id"]
        .as_u64()
        .map(|id| id.to_string())
        .unwrap_or_default();
    media.author = user.and_then(|u| u["username"].as_str()).map(str::to_owned);
    media.duration = track["duration"].as_u64().map(|ms| ms as f64 / 1000.0);
    media.thumbnail = track["artwork_url"]
        .as_str()
        .map(|value| value.replace("-large.jpg", "-t500x500.jpg"));
    for transcoding in track["media"]["transcodings"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(address) = transcoding["url"].as_str() else {
            continue;
        };
        let mut address = address.to_owned();
        if let Some(id) = client_id {
            let separator = if address.contains('?') { '&' } else { '?' };
            address.push_str(&format!("{separator}client_id={id}"));
        }
        let mut format = MediaFormat::new(
            transcoding["format"]["protocol"]
                .as_str()
                .unwrap_or("stream"),
            address,
            MediaKind::Audio,
        );
        format.label = transcoding["quality"].as_str().map(str::to_owned);
        media.add(format);
    }
    if media.formats.is_empty() {
        None
    } else {
        Some(media)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hydration_transcodings() {
        let state: Value = serde_json::from_str(r#"[
          {"hydratable":"user","username":"gardener"},
          {"hydratable":"track","id":42,"title":"Bloom","duration":180000,
           "artwork_url":"https://art/p.jpg",
           "media":{"transcodings":[{"url":"https://api/stream","quality":"mp3","format":{"protocol":"progressive"}}]}}
        ]"#).unwrap();
        let url = Url::parse("https://soundcloud.com/gardener/bloom").unwrap();
        let media = parse_hydration(&state, &url, Some("abc")).unwrap();
        assert_eq!(media.title, "Bloom");
        assert_eq!(media.author.as_deref(), Some("gardener"));
        assert_eq!(media.duration, Some(180.0));
        assert!(media.formats[0].url.ends_with("client_id=abc"));
    }
}