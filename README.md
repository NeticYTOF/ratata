# RATATA

FAST NATIVE DOWNLOADER

RATATA saves video audio and images from public links
20 named services plus direct media links and generic pages
download by link or by song name
no account needed
no API key needed
no cookies needed for public links

## WHY

built in Rust
parallel segmented downloads
resume after interruption
clean progress screen
private links work with cookies

## INSTALL

WINDOWS x86_64

download ratata-v0.2.0-windows-x64.zip from

https://github.com/NeticYTOF/ratata/releases/tag/v0.2.0

unzip
keep ffmpeg.exe next to ratata.exe

    ratata.exe --help

FROM SOURCE (Windows and Linux)

    cargo install --git https://github.com/NeticYTOF/ratata

needs ffmpeg on PATH or next to the binary

## RUN

    ratata https://www.youtube.com/watch?v=...
    ratata https://www.instagram.com/reel/...
    ratata "https://www.youtube.com/playlist?list=PL..."
    ratata --mp3 https://soundcloud.com/forss/flickermood
    ratata mp3 "https://open.spotify.com/track/..."
    ratata "Blinding Lights"
    ratata "DNA Kendrick Lamar"
    ratata info https://www.youtube.com/watch?v=...

no args opens a prompt
paste a link or a song name
answer VIDEO or MP3

SONG NAMES

plain text is treated as a song search
metadata from Apple Music
the original track is preferred over covers and remixes
audio matched on a public YouTube source

PUBLIC PLAYLISTS

YouTube
Spotify
Apple Music

every track queued

KEYS

Esc back to start
q quit
p pause
up down select
summary waits for a key

MP3

--mp3 saves tagged MP3
192 kbps
ID3 tags
cover art
needs ffmpeg next to ratata or on PATH

SPOTIFY APPLE MUSIC DEEZER

NOT downloaded from those services
their streams are DRM
metadata and cover art read from the service
audio matched on a public YouTube source
tracks queued one by one

PLAIN MODE

--no-tui
non interactive exits normally

MORE

ratata --help-all

## SUPPORTED

20 named services

YouTube
YouTube Music
Instagram
X Twitter
TikTok
Reddit
Vimeo
Dailymotion
Streamable
Twitch clips
SoundCloud
Imgur
Pinterest
Bilibili
Kick
Facebook
Spotify
Apple Music
Deezer
Bandcamp

plus direct media links
plus generic pages with Open Graph or JSON LD

NOT SUPPORTED

Tidal
Amazon Music
streams are DRM

JioSaavn
Gaana
no clean route yet

private posts

    ratata URL --cookies cookies.txt

some sites block datacenter IPs
Reddit often
Bilibili Vimeo SoundCloud sometimes
errors stay short
verbose keeps full detail

## CONFIG

settings in config dir
ratata/config.toml

    ratata config init
    ratata config show

defaults

downloads to ~/Downloads/Ratata
8 segments
3 concurrent downloads
4 retries

flags

--output
--segments
--retries
--overwrite

## DEVELOP

    cargo test --all-targets
    cargo clippy --all-targets -- -D warnings
    python scripts/bench.py --ratata target/release/ratata

CI builds on Windows and Linux when Actions is enabled

## LICENSE

MIT
