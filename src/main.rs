use anyhow::{Context, Result, anyhow};
use clap::{CommandFactory, Parser, Subcommand};
use ratata::media::audio::AudioMeta;
use ratata::{
    Config, DownloadJob, Media, MediaFormat, MediaKind, download, extract, http, sanitize_error,
    sanitize_filename,
};
use std::collections::HashSet;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;
use url::Url;

#[derive(Parser, Debug)]
#[command(
    name = "ratata",
    version,
    about = "Download videos, audio and images from social sites — fast and simple.",
    after_help = "Examples:\n  ratata https://www.youtube.com/watch?v=...\n  ratata https://www.instagram.com/reel/...\n  ratata info https://vimeo.com/...\n\nRun ratata --help-all for advanced options."
)]
struct Cli {
    /// Optional command; omit it to download the URLs you pass.
    #[command(subcommand)]
    command: Option<Command>,

    /// URLs to download
    urls: Vec<String>,

    /// Show every advanced option
    #[arg(long, global = true)]
    help_all: bool,

    /// Save into this folder or file
    #[arg(short, long, global = true)]
    output: Option<String>,

    /// Save as MP3 with tags and cover art
    #[arg(long, global = true)]
    mp3: bool,
    /// Choose a specific format
    #[arg(short, long, global = true, hide = true)]
    format: Option<String>,

    /// Turn off the progress screen
    #[arg(long, global = true, hide = true)]
    no_tui: bool,

    /// Connections per file
    #[arg(long, global = true, hide = true)]
    segments: Option<usize>,

    /// Retries per connection
    #[arg(long, global = true, hide = true)]
    retries: Option<u8>,

    /// Audio only
    #[arg(long, global = true, hide = true)]
    audio_only: bool,

    /// List what is available
    #[arg(long, global = true, hide = true)]
    list_formats: bool,

    /// Download every quality or image
    #[arg(long, global = true, hide = true)]
    all_formats: bool,

    /// Netscape cookie file for private posts
    #[arg(long, global = true, hide = true)]
    cookies: Option<String>,

    /// Replace files with the same name
    #[arg(long, global = true, hide = true)]
    overwrite: bool,

    /// Keep the original audio file after MP3 conversion
    #[arg(long, global = true, hide = true)]
    keep_source: bool,
    /// Import cookies exported from a browser profile
    #[arg(long, global = true, hide = true)]
    cookies_from_browser: Option<String>,
    /// Extra diagnostics
    #[arg(long, global = true, hide = true)]
    verbose: bool,
}

#[derive(Subcommand, Debug)]
enum Command {
    #[command(alias = "dl", alias = "get", about = "Download one or more URLs")]
    Download { urls: Vec<String> },
    #[command(about = "Download a link as a tagged MP3")]
    Mp3 { url: String },
    #[command(about = "Show details and available formats for a URL")]
    Info { url: String },
    #[command(about = "List available formats for a URL")]
    Formats { url: String },
    #[command(about = "Manage saved settings")]
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Subcommand, Debug)]
enum ConfigAction {
    Show,
    Init,
    Path,
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("\n{}", friendly_error(&error));
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    if cli.help_all {
        let mut command = Cli::command();
        for name in [
            "format",
            "no_tui",
            "segments",
            "retries",
            "audio_only",
            "list_formats",
            "all_formats",
            "cookies",
            "keep_source",
            "cookies_from_browser",
            "overwrite",
            "verbose",
        ] {
            command = command.mut_arg(name, |arg| arg.hide(false));
        }
        command.print_help()?;
        return Ok(());
    }

    let mut config = Config::load().context("Loading your saved settings failed")?;
    if let Some(n) = cli.segments {
        config.segments = n.clamp(1, 64);
    }
    if let Some(n) = cli.retries {
        config.retries = n;
    }
    if cli.no_tui {
        config.tui = false;
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        config.tui = false;
    }
    if cli.overwrite {
        config.overwrite = true;
    }
    if cli.verbose {
        config.keyring = true;
    }
    if let Some(path) = cli.cookies.as_deref() {
        config.cookies = Some(
            ratata::expand_tilde_path(path)
                .to_string_lossy()
                .into_owned(),
        );
    }
    if let Some(browser) = cli.cookies_from_browser.as_deref() {
        let path = Config::path()?
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join(format!("{browser}.cookies.txt"));
        if !path.exists() {
            return Err(anyhow!(
                "No exported cookie file for {browser} at {}. Export Netscape cookies from your browser and save it there",
                path.display()
            ));
        }
        config.cookies = Some(path.to_string_lossy().into_owned());
    }

    let mut mp3_mode = cli.mp3;
    let mut urls = Vec::new();
    match cli.command {
        Some(Command::Config { action }) => {
            match action {
                ConfigAction::Show => println!("{}", toml::to_string_pretty(&config)?),
                ConfigAction::Init => println!("Saved settings to {}", config.save()?.display()),
                ConfigAction::Path => println!("{}", Config::path()?.display()),
            }
            return Ok(());
        }
        Some(Command::Info { url }) | Some(Command::Formats { url }) => {
            let client = http::build_client(&config)?;
            let media = extract::extract(&url, &client, &config).await?;
            print_media(&media);
            return Ok(());
        }
        Some(Command::Mp3 { url }) => {
            mp3_mode = true;
            urls.push(url);
        }
        Some(Command::Download { urls: given }) => urls.extend(given),
        None => urls.extend(cli.urls),
    }

    loop {
        if urls.is_empty() {
            if io::stdin().is_terminal() {
                print_banner();
                println!("  Paste a link from YouTube, Instagram, Spotify and more.");
                println!(
                    "  Playlists work too — paste a YouTube playlist link to queue every video.\n"
                );
                urls.push(prompt_url()?);
                if !mp3_mode && !cli.audio_only && !cli.all_formats && !cli.list_formats {
                    mp3_mode = prompt_mp3()?;
                }
            } else {
                Cli::command().print_help()?;
                return Ok(());
            }
        }

        let client = http::build_client(&config)?;
        let mut jobs: Vec<DownloadJob> = Vec::new();
        let mut used_paths: HashSet<PathBuf> = HashSet::new();
        let mut next_id = 0usize;
        for url in urls.iter() {
            let mut sources: Vec<(Media, Option<AudioMeta>)> = Vec::new();
            let mut song_search = false;
            let parsed = match Url::parse(url) {
                Ok(parsed)
                    if matches!(parsed.scheme(), "http" | "https")
                        && parsed.host_str().is_some() =>
                {
                    parsed
                }
                _ => {
                    println!("  · Searching for \"{url}\"…");
                    let _ = io::stdout().flush();
                    let track = match tokio::time::timeout(
                        std::time::Duration::from_secs(20),
                        extract::music::search_track_by_name(url, &client),
                    )
                    .await
                    {
                        Ok(Ok(track)) => track,
                        Ok(Err(error)) => {
                            jobs.push(invalid_job(next_id, url, &friendly_short_reason(&error)));
                            next_id += 1;
                            continue;
                        }
                        Err(_) => {
                            jobs.push(invalid_job(next_id, url, "Search timed out. Try again."));
                            next_id += 1;
                            continue;
                        }
                    };
                    println!(
                        "  · {} - {} → matched on YouTube Music (audio)",
                        track.artist, track.title
                    );
                    let _ = io::stdout().flush();
                    match tokio::time::timeout(
                        std::time::Duration::from_secs(30),
                        extract::music::match_on_youtube(&track, &client),
                    )
                    .await
                    {
                        Ok(Ok(media)) => {
                            let meta = AudioMeta {
                                title: track.title.clone(),
                                artist: track.artist.clone(),
                                album: track.album.clone(),
                                year: track.year,
                                track: track.track,
                                artwork: track.artwork.clone(),
                            };
                            sources.push((media, Some(meta)));
                            song_search = true;
                            Url::parse("https://song-search.invalid/").unwrap()
                        }
                        Ok(Err(error)) => {
                            jobs.push(invalid_job(next_id, url, &friendly_short_reason(&error)));
                            next_id += 1;
                            continue;
                        }
                        Err(_) => {
                            jobs.push(invalid_job(
                                next_id,
                                url,
                                "Matching this track on YouTube Music timed out.",
                            ));
                            next_id += 1;
                            continue;
                        }
                    }
                }
            };
            if song_search {
                // Song search already produced the source above.
            } else if extract::youtube::is_playlist(&parsed) {
                println!("  · Reading playlist…");
                let _ = io::stdout().flush();
                match extract::youtube::playlist_video_ids(&parsed, &client, &config).await {
                    Ok(ids) => {
                        println!("  · {} videos in playlist", ids.len());
                        for id in ids {
                            let watch = format!("https://www.youtube.com/watch?v={id}");
                            match extract::extract(&watch, &client, &config).await {
                                Ok(media) => sources.push((media, None)),
                                Err(error) => {
                                    jobs.push(invalid_job(
                                        next_id,
                                        &watch,
                                        &friendly_short_reason(&error),
                                    ));
                                    next_id += 1;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        jobs.push(invalid_job(next_id, url, &friendly_short_reason(&error)));
                        next_id += 1;
                    }
                }
            } else if extract::music::is_spotify(&parsed)
                || extract::music::is_apple_music(&parsed)
                || extract::music::is_deezer(&parsed)
            {
                println!("  · Reading track metadata…");
                let _ = io::stdout().flush();
                let tracks = tokio::time::timeout(
                    std::time::Duration::from_secs(20),
                    extract::music::metadata(&parsed, &client),
                )
                .await
                .context("Reading track metadata timed out")??;
                for track in tracks {
                    println!("  · {} → matched on YouTube Music (audio)", track.source);
                    let _ = io::stdout().flush();
                    let media = tokio::time::timeout(
                        std::time::Duration::from_secs(30),
                        extract::music::match_on_youtube(&track, &client),
                    )
                    .await
                    .context("Matching this track on YouTube Music timed out")??;
                    let meta = AudioMeta {
                        title: track.title.clone(),
                        artist: track.artist.clone(),
                        album: track.album.clone(),
                        year: track.year,
                        track: track.track,
                        artwork: track.artwork.clone(),
                    };
                    sources.push((media, Some(meta)));
                }
            } else {
                match extract::extract(url, &client, &config).await {
                    Ok(media) => sources.push((media, None)),
                    Err(error) => {
                        jobs.push(invalid_job(next_id, url, &friendly_short_reason(&error)));
                        next_id += 1;
                        continue;
                    }
                }
            }

            for (media, meta) in sources {
                let mut media = media;
                if mp3_mode && meta.is_none() {
                    media.title = clean_music_title(&media.title);
                }
                if cli.list_formats {
                    print_media(&media);
                    continue;
                }
                let prefer_audio = mp3_mode
                    || cli.audio_only
                    || song_search
                    || extract::music::is_youtube_music(&parsed);
                let choices: Vec<(MediaFormat, Option<String>)> = if cli.all_formats {
                    media
                        .formats
                        .iter()
                        .cloned()
                        .map(|format| {
                            let suffix = format!(
                                "{}_{}",
                                format.kind.label(),
                                sanitize_filename(&format.id)
                            );
                            (format, Some(suffix))
                        })
                        .collect()
                } else {
                    vec![(
                        choose_format(&media, cli.format.as_deref(), prefer_audio)?,
                        None,
                    )]
                };
                for (format, suffix) in choices {
                    let base = destination_for(
                        &media,
                        &format,
                        &config,
                        cli.output.as_deref(),
                        suffix.as_deref(),
                        &mut used_paths,
                    )?;
                    let (destination, temp, mp3) = if mp3_mode {
                        let mut meta = meta.clone().unwrap_or_else(|| AudioMeta {
                            title: media.title.clone(),
                            artist: media.author.clone().unwrap_or_default(),
                            artwork: media.thumbnail.clone(),
                            ..AudioMeta::default()
                        });
                        meta.title = clean_music_title(&meta.title);
                        (base.with_extension("mp3"), Some(base), Some(meta))
                    } else {
                        (base, None, None)
                    };
                    used_paths.insert(destination.clone());
                    jobs.push(DownloadJob {
                        id: next_id,
                        media: media.clone(),
                        format,
                        destination,
                        temp,
                        mp3,
                        keep_source: cli.keep_source,
                        validation_error: None,
                    });
                    next_id += 1;
                }
            }
        }
        if jobs.is_empty() {
            return Ok(());
        }
        if jobs.iter().any(|job| job.media.platform.contains('→')) {
            println!("  note: audio matched on a public YouTube source, not Spotify/Apple");
        }
        let client = Arc::new(client);
        let outcome = if config.tui && !cli.no_tui {
            ratata::ui::run(jobs, config.clone(), client).await?
        } else {
            download::run_plain(jobs, &config, client).await?;
            ratata::ui::RunOutcome::Quit
        };
        if outcome == ratata::ui::RunOutcome::Back {
            urls.clear();
            print_banner();
            println!("  Back to start. Paste another link, or press Ctrl+C to quit.\n");
            continue;
        }
        break;
    }
    Ok(())
}

fn clean_music_title(title: &str) -> String {
    let pattern =
        r"(?i)\([^)]*(official|remaster|video|audio|lyric|visualizer|hd|hq|4k|live|cover)[^)]*\)";
    let cleaned = match regex::Regex::new(pattern) {
        Ok(regex) => regex.replace_all(title, "").into_owned(),
        Err(_) => title.to_owned(),
    };
    let cleaned = cleaned.trim();
    if let Some((_artist, song)) = cleaned.split_once(" - ") {
        return song.trim().to_owned();
    }
    cleaned.to_owned()
}

fn print_banner() {
    let colored = std::env::var("NO_COLOR").is_err();
    if colored {
        ratata::ui::enable_color();
    }
    for row in ratata::ui::logo() {
        if colored {
            println!("\x1b[36m  {row}\x1b[0m");
        } else {
            println!("  {row}");
        }
    }
    println!();
}
fn prompt_url() -> Result<String> {
    print!("Paste a link to download: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let url = line.trim();
    if url.is_empty() {
        return Err(anyhow!(
            "No link entered. Run ratata --help to see examples."
        ));
    }
    Ok(url.to_owned())
}

fn prompt_mp3() -> Result<bool> {
    print!("Video or MP3? [v/m]: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "m" | "mp3" | "audio"
    ))
}

fn friendly_error(error: &anyhow::Error) -> String {
    let message = sanitize_error(&format!("{error:#}"));
    let lower = message.to_ascii_lowercase();
    let suggestion = if lower.contains("unsupported url") || lower.contains("not supported") {
        "Check that the link is complete, or paste a direct media link such as .mp4 or .m3u8."
    } else if lower.contains("bot") || lower.contains("sign in") || lower.contains("captcha") {
        "The site asked for a bot check. Export your browser cookies and retry with --cookies cookies.txt (or --cookies-from-browser BROWSER)."
    } else if lower.contains("no media formats") || lower.contains("no matching format") {
        "The post may be private or restricted. Try ratata info LINK, or use --cookies with a cookie file."
    } else if lower.contains("403") || lower.contains("401") || lower.contains("forbidden") {
        "That site refused the request. Try again later, or pass --cookies cookies.txt if you are logged in."
    } else if lower.contains("dns") || lower.contains("connect") || lower.contains("timed out") {
        "Check your internet connection and try again."
    } else {
        "Run ratata --help for examples, or ratata --help-all for advanced options."
    };
    format!("Ratata hit a problem: {message}\n\nTry: {suggestion}")
}

fn invalid_job(id: usize, raw: &str, reason: &str) -> DownloadJob {
    let mut media = Media::new("link", raw, raw);
    media.title = raw.to_owned();
    DownloadJob {
        id,
        media,
        format: MediaFormat::new("none", "https://invalid.local/", MediaKind::Other),
        destination: PathBuf::from("invalid-link"),
        temp: None,
        mp3: None,
        keep_source: false,
        validation_error: Some(reason.to_owned()),
    }
}

fn friendly_short_reason(error: &anyhow::Error) -> String {
    let message = error.to_string().to_ascii_lowercase();
    if message.contains("403") || message.contains("forbidden") {
        "HTTP 403 blocked by site".into()
    } else if message.contains("401") {
        "HTTP 401 sign-in required".into()
    } else if message.contains("no media formats") || message.contains("no matching format") {
        "No playable media found".into()
    } else if message.contains("unsupported url") {
        "That link is not supported".into()
    } else if message.contains("timed out") || message.contains("stalled") {
        "The site timed out".into()
    } else {
        "Could not read this link".into()
    }
}

fn choose_format(media: &Media, requested: Option<&str>, audio_only: bool) -> Result<MediaFormat> {
    let chosen = if audio_only {
        media.best_audio().or_else(|| media.best_video())
    } else {
        match requested {
            None | Some("best") => media
                .best_video()
                .or_else(|| media.best_audio())
                .or_else(|| media.best_image()),
            Some("worst") => media
                .formats
                .iter()
                .filter(|f| f.kind == MediaKind::Video)
                .min_by_key(|f| f.quality()),
            Some(id) => media.formats.iter().find(|f| f.id == id),
        }
    };
    chosen
        .cloned()
        .ok_or_else(|| anyhow!("No matching format for this link"))
}

fn destination_for(
    media: &Media,
    format: &MediaFormat,
    config: &Config,
    output: Option<&str>,
    suffix: Option<&str>,
    used: &mut HashSet<PathBuf>,
) -> Result<PathBuf> {
    let explicit_file = output
        .map(PathBuf::from)
        .filter(|p| p.extension().is_some());
    let base = if let Some(file) = explicit_file {
        ratata::expand_tilde_path(&file.to_string_lossy())
    } else {
        let dir = output
            .map(ratata::expand_tilde_path)
            .unwrap_or(config.output_dir()?);
        std::fs::create_dir_all(&dir)?;
        dir.join(format!(
            "{}{}.{}",
            sanitize_filename(&media.title),
            suffix
                .map(|s| format!("_{}", s.trim_matches('_')))
                .unwrap_or_default(),
            format.ext
        ))
    };
    let available = |path: &PathBuf| !used.contains(path) && (!path.exists() || config.overwrite);
    if available(&base) {
        used.insert(base.clone());
        return Ok(base);
    }
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ratata-download".into());
    let ext = base
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| format.ext.clone());
    for n in 1..1000 {
        let candidate = base.with_file_name(format!("{stem} ({n}).{ext}"));
        if available(&candidate) {
            used.insert(candidate.clone());
            return Ok(candidate);
        }
    }
    Err(anyhow!("No free filename for {}", base.display()))
}

fn print_media(media: &Media) {
    println!("\n  {} — {}", media.platform, media.title);
    if let Some(author) = &media.author {
        println!("    by {author}");
    }
    if let Some(duration) = media.duration {
        println!("    duration {duration:.1}s");
    }
    println!("\n    ID           TYPE      EXT      RES       FPS      SIZE");
    for format in &media.formats {
        println!("    {}", format.describe());
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_music_titles() {
        assert_eq!(
            clean_music_title(
                "Rick Astley - Never Gonna Give You Up (Official Video) (4K Remaster)"
            ),
            "Never Gonna Give You Up"
        );
        assert_eq!(clean_music_title("Song (Official Audio)"), "Song");
    }

    #[test]
    fn launch_banner_matches_ui_banner() {
        let banner = ratata::ui::logo();
        assert_eq!(banner.len(), 5);
        for row in banner {
            assert_eq!(row.chars().count(), 35, "banner row: {row}");
        }
    }

    #[test]
    fn unique_destinations_use_parenthesised_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            output_dir: dir.path().to_string_lossy().into_owned(),
            ..Config::default()
        };
        let media = Media::new(
            "streamable",
            "https://streamable.com/moo",
            "Please dont eat me!",
        );
        let format = MediaFormat::new("f1", "https://cdn.example/a.mp4", MediaKind::Video);
        let mut used = HashSet::new();
        let first = destination_for(&media, &format, &config, None, None, &mut used).unwrap();
        let second = destination_for(&media, &format, &config, None, None, &mut used).unwrap();
        assert_eq!(first.file_name().unwrap(), "Please dont eat me!.mp4");
        assert_eq!(second.file_name().unwrap(), "Please dont eat me! (1).mp4");
    }

    #[test]
    fn invalid_link_job_is_flagged_with_reason() {
        let job = invalid_job(7, "not-a-url", "That does not look like a link");
        assert_eq!(
            job.validation_error.as_deref(),
            Some("That does not look like a link")
        );
        assert!(job.temp.is_none() && job.mp3.is_none());
        assert_eq!(
            friendly_short_reason(&anyhow!("HTTP 403 Forbidden")),
            "HTTP 403 blocked by site"
        );
    }
}