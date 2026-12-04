# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.9] - 2026-12-04

### Fixed

- Seeking a Jellyfin file no longer restarts the song. A `timeOffset` seek is forwarded as-is and is not replaced with the start of the file when Subfin's transcode rejects a `Range` header. Files that are already the codec the player asked for are served directly, so the player can byte-seek, and a sized response advertises `Accept-Ranges: bytes`
- Album, song, playlist, and search credits use one artist name and id across Jellyfin and Bandcamp. A client that groups by `artist` or `artistId` follows the artist index. `feat.` / `ft.` / `featuring` credits fold into that artist

## [0.1.8] - 2026-12-04

### Fixed

- Stop asking Bandcamp for lyrics, album notes, similar songs, and ratings. Those methods never reach its Subsonic app, and the client gets an empty result instead of a `bad version` error
- Answer `getPodcasts` with an empty list
- Skip a full Jellyfin recrawl when Subfin's JSON `getIndexes` has no `lastModified`. The next refresh compares an artist/album fingerprint instead
- If a Jellyfin transcode request returns 404, stream the original file and then the other library's copy
- Treat an artist as one person across Jellyfin and Bandcamp when the names differ by accents, apostrophes, "&" / "and", a leading "The", or "Name, The". Opening that artist shows both discographies

## [0.1.7] - 2026-12-02

Fork of [andvision/fugue](https://github.com/andvision/fugue) with accommodations for [Bandcamp's Subsonic beta](https://github.com/cenobitedk/bandcamp-subsonic-spec), so one client can browse Jellyfin (via Subfin) and a Bandcamp collection together.

### Added

- Detect Bandcamp backends from the server URL, or set `quirks = "bandcamp"`
- Send the `.view` suffix Bandcamp requires on playlist methods
- Check Bandcamp logins with `getLicense` instead of `ping`
- Normalize Bandcamp dates to ISO 8601 so "newest" sorts next to Jellyfin
- Repair `getIndexes` so the artist index is under `indexes` and `artists`
- Skip a full Bandcamp recrawl when the artist/album fingerprint is unchanged
- Map `getAlbumList`, `search2`, `getStarred2`, and `download` onto methods Bandcamp implements
- Serve random Bandcamp songs from the local cache
- Follow Bandcamp's stream and cover-art redirects, and forward `Range`

## [0.1.6](https://github.com/mrboatsman/fugue/compare/v0.1.5...v0.1.6) - 2026-04-09

### Added

- Party mode with direct DJ↔follower P2P link and HTTP→Iroh auto-upgrade
- Add /admin/playlist-join endpoint and admin path support in Iroh bridge
- Add Subsonic-over-Iroh QUIC transport
- OpenSubsonic apiKeyAuthentication extension
- declare OpenSubsonic transcodeOffset & transcodeOffset extension
- Add OpenSubsonic Extension
- adaptive bitrate for P2P streaming
- P2P social layer with Iroh, collaborative playlists with CRDT sync
- incremental cache sync with change detection
- initial release of Fugue proxy

### Fixed

- Clean up stale albums from cache and use incremental sync on startup
- use release event instead of workflow_run for Docker image tagging
- only tag Docker image as latest/version on actual releases
- only tag Docker image as latest/version on release workflow
- collab playlist ownership
- CRDT sync reliability and cover art streaming from friends
- fetch tags in Docker workflow to detect releases
- trigger Docker build after release-plz creates tag
- include migrations directory in Docker build

### Other

- release v0.1.5
- release v0.1.4
- release v0.1.3
- correcting README and clearify parts
- add rustdoc comments and GitHub Pages publishing workflow
- release v0.1.2
- release v0.1.1
- Fix version number for release 0.1.0
- Bump version from 0.1.1 to 0.1.0
- release v0.1.1

## [0.1.5](https://github.com/mrboatsman/fugue/compare/v0.1.4...v0.1.5) - 2026-04-09

### Added

- Party mode with direct DJ↔follower P2P link and HTTP→Iroh auto-upgrade
- Add /admin/playlist-join endpoint and admin path support in Iroh bridge
- Add Subsonic-over-Iroh QUIC transport

### Fixed

- Clean up stale albums from cache and use incremental sync on startup

## [0.1.4](https://github.com/mrboatsman/fugue/compare/v0.1.3...v0.1.4) - 2026-03-18

### Added

- OpenSubsonic apiKeyAuthentication extension
- declare OpenSubsonic transcodeOffset & transcodeOffset extension
- Add OpenSubsonic Extension
- adaptive bitrate for P2P streaming
- P2P social layer with Iroh, collaborative playlists with CRDT sync
- incremental cache sync with change detection
- initial release of Fugue proxy

### Fixed

- only tag Docker image as latest/version on actual releases
- only tag Docker image as latest/version on release workflow
- collab playlist ownership
- CRDT sync reliability and cover art streaming from friends
- fetch tags in Docker workflow to detect releases
- trigger Docker build after release-plz creates tag
- include migrations directory in Docker build

### Other

- release v0.1.3
- correcting README and clearify parts
- add rustdoc comments and GitHub Pages publishing workflow
- release v0.1.2
- release v0.1.1
- Fix version number for release 0.1.0
- Bump version from 0.1.1 to 0.1.0
- release v0.1.1

## [0.1.3](https://github.com/mrboatsman/fugue/compare/v0.1.2...v0.1.3) - 2026-03-18

### Added

- OpenSubsonic apiKeyAuthentication extension
- declare OpenSubsonic transcodeOffset & transcodeOffset extension
- Add OpenSubsonic Extension
- adaptive bitrate for P2P streaming
- P2P social layer with Iroh, collaborative playlists with CRDT sync
- incremental cache sync with change detection

### Fixed

- only tag Docker image as latest/version on actual releases
- only tag Docker image as latest/version on release workflow
- collab playlist ownership
- CRDT sync reliability and cover art streaming from friends
- fetch tags in Docker workflow to detect releases

### Other

- correcting README and clearify parts
- add rustdoc comments and GitHub Pages publishing workflow

## [0.1.2](https://github.com/mrboatsman/fugue/compare/v0.1.1...v0.1.2) - 2026-03-15

### Fixed

- trigger Docker build after release-plz creates tag

## [0.1.1](https://github.com/mrboatsman/fugue/compare/v0.1.0...v0.1.1) - 2026-03-15

### Fixed

- include migrations directory in Docker build

### Other

- Fix version number for release 0.1.0
- Bump version from 0.1.1 to 0.1.0
- release v0.1.1

## [0.1.0](https://github.com/mrboatsman/fugue/compare/main...v0.1.1) - 2026-03-14

### Added

- initial release of Fugue proxy
