use crate::error::RatataError;
use crate::http::{browser_headers, get_text};
use crate::model::{Media, MediaFormat, MediaKind};
use anyhow::Result;
use regex::Regex;
use reqwest::Client;
use url::Url;

pub async fn extract(url: &Url, client: &Client) -> Result<Media> {
    let headers = browser_headers("https://bandcamp.com/");
    let raw = get_text(client, url.as_str(), &headers).await?;
    let page = raw.replace("&quot;", "\"").replace("&amp;", "&");
    let stream = Regex::new(r#""mp3-128"\s*:\s*"(https:[^"]+)""#)
        .ok()
        .and_then(|regex| regex.captures(&page))
        .map(|capture| capture[1].to_owned());
    let title = Regex::new(r#"<meta property="og:title" content="([^"]+)""#)
        .ok()
        .and_then(|regex| regex.captures(&page))
        .map(|capture| capture[1].to_owned())
        .unwrap_or_else(|| "Bandcamp track".to_owned());
    let thumbnail = Regex::new(r#"<meta property="og:image" content="([^"]+)""#)
        .ok()
        .and_then(|regex| regex.captures(&page))
        .map(|capture| capture[1].to_owned());
    if let Some(address) = stream {
        let mut media = Media::new(
            "Bandcamp",
            url.to_string(),
            title.chars().take(140).collect::<String>(),
        );
        media.thumbnail = thumbnail;
        let mut format = MediaFormat::new("audio", address, MediaKind::Audio);
        format.label = Some("mp3-128".into());
        media.add(format);
        return Ok(media);
    }
    Err(RatataError::Extraction("Bandcamp stream not found".into()).into())
}
