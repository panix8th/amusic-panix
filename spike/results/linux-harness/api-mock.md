# API spike (Apple Music API from Rust)

- Measured: 2026-12-10T16:45:41Z on Ubuntu 24.04.5 LTS (Linux 6.18.44-fc-v1478) - NOT a Windows measurement
- **API base http://127.0.0.1:8771 is not Apple's API.** This run tested the probe code against a stand-in server; its results say nothing about Apple Music.
- Storefront de; Music User Token: yes; 65 requests in 1.1 s; first request (TLS + HTTP/2 setup) 5.4 ms; HTTP 429 answers: 1

## Capabilities

| Feature | Result | Evidence |
| --- | --- | --- |
| Music User Token accepted (/v1/me/storefront) | works | storefront de |
| Developer token accepted | works | catalog calls succeed |
| Charts (songs, albums, playlists, music videos) | works | 10 songs, 10 albums, 1 playlists, 1 videos |
| Charts for another country (storefront switch) | works | us: 10 songs, 5 of them also in the de top 10 |
| Genres | works | 2 genres |
| Charts per genre (browse by genre) | works | genre 14: 20 items |
| Catalog search (grouped, with top results) | works | 1 ms; albums 1, artists 1, songs 10, top 1 |
| Search hints (type-ahead terms) | works | 3 terms for "lov" in 1 ms |
| Search suggestions (terms + top results) | works | 2 suggestions in 1 ms |
| Map title + artist (SMTC) to a catalog id | partial | top search hit was the right song for 5 of 10 chart songs; p50 1 ms |
| Look up songs by ISRC | works | 1 match(es) |
| Song details (+ audioTraits / audioVariants) | works | audioTraits ["lossless","lossy-stereo","hi-res-lossless"], audioVariants null, hasLyrics true, isAppleDigitalMaster true |
| Audio badges per album (Lossless / Hi-Res / Atmos) | works | chart albums: dolby-atmos 5/10, hi-res-lossless 3/10, lossless 10/10, lossy-stereo 10/10 |
| Editorial notes, label, release date | works | editorialNotes on 4/10 chart albums; recordLabel present: true |
| Artwork at exact pixel sizes ({w}x{h} template) | works | 160px → [160,160] 2.0 KB; 320px → [320,320] 2.0 KB; 600px → [600,600] 2.0 KB |
| Batch lookup by id (up to 300 per request) | works | 10 of 10 songs in one request, 1 ms |
| Artist pages (discography, singles, appears on, similar) | partial | full-albums 2, singles 2, appears-on-albums 2, compilation-albums 2, live-albums 2, similar-artists 2, top-songs 2, latest-release 2, top-music-videos 2; failed: featured-playlists: HTTP 404 (40400 Resource Not Found) |
| Station from a song | works | 1 station(s) |
| Station from an artist | works | 1 station(s) |
| Station from an album | not documented | albums have no station relationship; start the station of the album's first song or of its artist |
| Live radio stations | works | 1 station(s) |
| Personal station | works | 1 station(s) |
| Library songs: paging | works | 250 items in 3 page(s), p50 2 ms/page; meta.total 250; next links yes |
| Library albums: paging | works | 120 items in 2 page(s), p50 2 ms/page; meta.total 120; next links yes |
| Library playlists: paging | works | 5 items in 1 page(s), p50 1 ms/page; meta.total 5; next links no (single page) |
| Library artists: paging | works | 3 items in 1 page(s), p50 3 ms/page; meta.total 3; next links no (single page) |
| Library music-videos: paging | works | 0 items in 1 page(s), p50 1 ms/page; meta.total 0; next links no (single page) |
| Library playlist tracks | works | 3 tracks on the first page |
| Library songs with their catalog versions (include=catalog) | works | 50/100 songs carry a catalog resource; 3 ms, 57 KB per 100 |
| Compressed responses (Accept-Encoding: gzip) | works | 100 library songs: 1.3 KB on the wire with gzip vs 25.9 KB uncompressed |
| Library search (server side) | works | 1 results in 1 ms (Tempo searches its own SQLite index; this is the fallback) |
| Recently added | works | 10 items |
| Recommendations (Home: made for you, mixes) | works | 1 groups: music-recommendations (2 items) |
| Recently played (albums, playlists, stations) | works | 5 items |
| Recently played tracks | works | 5 tracks |
| Recent radio stations | works | 5 stations |
| Heavy rotation | works | 5 items |
| Read ratings (love / dislike) | works | HTTP 404 = the song has no rating (documented answer) |
| Love / unlove (ratings write) | works | PUT 200 → read back loved; restore 204 → rating none (was none) |
| Add to library | works | HTTP 202 for a song already in the library (no change) |
| Create playlist (with a first track) | works | HTTP 201: "Tempo Phase 0 test (safe to delete)" created |
| Add tracks to a playlist | works | HTTP 204; playlist now lists 2 track(s) |
| Rename a playlist | not documented | no documented endpoint (PATCH on library playlists is not in Apple's reference); not attempted |
| Remove tracks from a playlist | not documented | no documented endpoint; not attempted |
| Delete a playlist | not documented | no documented endpoint; not attempted |
| Remove items from the library | not documented | no documented endpoint; not attempted |
| Lyrics from Apple | not documented | no documented endpoint for third parties; Tempo uses LRCLIB (spec) |
| Lossless / Hi-Res playback through MusicKit JS | not available | MusicKit JS plays AAC 256 kbps; the badges above are catalog metadata only |

## Library paging (100 per page)

| Type | Pages read | Items | meta.total | ms/page p50 | KB/page | Full sync est. s | With catalog id | Attributes present |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| songs | 3 | 250 | 250 | 1.8 | 25.9 | 0.0 | 125 | albumName 100%, artistName 100%, durationInMillis 100%, genreNames 100%, name 100%, playParams 100% |
| albums | 2 | 120 | 120 | 1.55 | 14.7 | 0.0 | 0 | dateAdded 100%, name 100%, trackCount 100% |
| playlists | 1 | 5 | 5 | 1.1 | 0.8 | 0.0 | 0 | canEdit 100%, dateAdded 100%, name 100% |
| artists | 1 | 3 | 3 | 3.1 | 0.3 | 0.0 | 0 | name 100% |
| music-videos | 1 | 0 | 0 | 1.3 | 0.0 | 0.0 | 0 |  |

## Memory of this process (reqwest + tokio + native TLS)

| Checkpoint | Private WS MB | Commit MB | WS MB |
| --- | --- | --- | --- |
| process start | 0.9 | - | 6.1 |
| after first requests (TLS, HTTP/2 up) | 2.8 | - | 13.1 |
| after catalog checks | 2.8 | - | 13.1 |
| after library paging (responses dropped) | 3.2 | - | 13.5 |

## Requests

| Check | Method | Path | Status | ms | KB | Items | HTTP | Note |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| me: storefront | GET | `/v1/me/storefront` | 200 | 5.4 | 0.1 | 1 | HTTP/1.0 |  |
| catalog: charts | GET | `/v1/catalog/de/charts?types=songs,albums,playlists,music-videos&limit=10` | 200 | 2.5 | 9.2 | 22 | HTTP/1.0 |  |
| catalog: charts, second storefront | GET | `/v1/catalog/us/charts?types=songs&limit=10` | 200 | 2.7 | 5.5 | 10 | HTTP/1.0 |  |
| catalog: genres | GET | `/v1/catalog/de/genres?limit=50` | 200 | 1.3 | 0.1 | 2 | HTTP/1.0 |  |
| catalog: charts by genre | GET | `/v1/catalog/de/charts?types=songs,albums&genre=14&limit=5` | 200 | 1.3 | 9.0 | 20 | HTTP/1.0 |  |
| catalog: search | GET | `/v1/catalog/de/search?term=love&types=songs,albums,artists,playlists,stations,music-videos&limit=10&with=topResults` | 200 | 1.2 | 6.4 | 13 | HTTP/1.0 |  |
| catalog: search hints | GET | `/v1/catalog/de/search/hints?term=lov&limit=10` | 200 | 1.0 | 0.1 | 3 | HTTP/1.0 |  |
| catalog: search suggestions | GET | `/v1/catalog/de/search/suggestions?term=lov&kinds=terms,topResults&types=songs,albums,artists&limit=10` | 200 | 1.0 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: songs by ISRC | GET | `/v1/catalog/de/songs?filter[isrc]=QZ0000000000` | 200 | 1.0 | 0.6 | 1 | HTTP/1.0 |  |
| catalog: song (extend=audioVariants) | GET | `/v1/catalog/de/songs/1000000000?extend=audioVariants&include=artists,albums` | 200 | 0.9 | 0.6 | 1 | HTTP/1.0 |  |
| catalog: albums batch (extend=audioVariants) | GET | `/v1/catalog/de/albums?ids=2000,2001,2002,2003,2004,2005,2006,2007,2008,2009&extend=audioVariants` | 200 | 0.9 | 3.4 | 10 | HTTP/1.0 |  |
| catalog: songs batch | GET | `/v1/catalog/de/songs?ids=1000000000,1000000001,1000000002,1000000003,1000000004,1000000005,1000000006,1000000007,1000000008,1000000009` | 200 | 1.1 | 5.4 | 10 | HTTP/1.0 |  |
| catalog: artist view full-albums | GET | `/v1/catalog/de/artists/900/view/full-albums?limit=10` | 200 | 1.0 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: artist view singles | GET | `/v1/catalog/de/artists/900/view/singles?limit=10` | 200 | 1.3 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: artist view appears-on-albums | GET | `/v1/catalog/de/artists/900/view/appears-on-albums?limit=10` | 200 | 1.0 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: artist view compilation-albums | GET | `/v1/catalog/de/artists/900/view/compilation-albums?limit=10` | 200 | 0.9 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: artist view live-albums | GET | `/v1/catalog/de/artists/900/view/live-albums?limit=10` | 200 | 1.1 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: artist view similar-artists | GET | `/v1/catalog/de/artists/900/view/similar-artists?limit=10` | 200 | 1.1 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: artist view top-songs | GET | `/v1/catalog/de/artists/900/view/top-songs?limit=10` | 200 | 4.4 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: artist view latest-release | GET | `/v1/catalog/de/artists/900/view/latest-release?limit=10` | 200 | 0.9 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: artist view featured-playlists | GET | `/v1/catalog/de/artists/900/view/featured-playlists?limit=10` | 404 | 1.0 | 0.1 | 0 | HTTP/1.0 | 40400 Resource Not Found |
| catalog: artist view top-music-videos | GET | `/v1/catalog/de/artists/900/view/top-music-videos?limit=10` | 200 | 2.5 | 0.6 | 2 | HTTP/1.0 |  |
| catalog: song station | GET | `/v1/catalog/de/songs/1000000000/station` | 200 | 0.8 | 0.1 | 1 | HTTP/1.0 |  |
| catalog: artist station | GET | `/v1/catalog/de/artists/900/station` | 200 | 1.1 | 0.0 | 1 | HTTP/1.0 |  |
| catalog: live radio stations | GET | `/v1/catalog/de/stations?filter[featured]=apple-music-live-radio` | 200 | 1.6 | 0.1 | 1 | HTTP/1.0 |  |
| catalog: personal station | GET | `/v1/catalog/de/stations?filter[identity]=personal` | 200 | 1.0 | 0.1 | 1 | HTTP/1.0 |  |
| me: library songs | GET | `/v1/me/library/songs?limit=100` | 200 | 3.0 | 25.9 | 100 | HTTP/1.0 |  |
| me: library albums | GET | `/v1/me/library/albums?limit=100` | 200 | 1.9 | 14.7 | 100 | HTTP/1.0 |  |
| me: library playlists | GET | `/v1/me/library/playlists?limit=100` | 200 | 1.1 | 0.8 | 5 | HTTP/1.0 |  |
| me: library artists | GET | `/v1/me/library/artists?limit=100` | 200 | 3.1 | 0.3 | 3 | HTTP/1.0 |  |
| me: library music-videos | GET | `/v1/me/library/music-videos?limit=100` | 200 | 1.3 | 0.0 | 0 | HTTP/1.0 |  |
| me: library playlist tracks | GET | `/v1/me/library/playlists/{library-id}/tracks?limit=100` | 200 | 1.1 | 1.6 | 3 | HTTP/1.0 |  |
| me: library songs page with catalog | GET | `/v1/me/library/songs?limit=100&include=catalog` | 200 | 3.0 | 57.3 | 100 | HTTP/1.0 |  |
| me: library search | GET | `/v1/me/library/search?term=…&types=library-songs,library-albums,library-artists,library-playlists&limit=10` | 200 | 1.2 | 0.3 | 1 | HTTP/1.0 |  |
| me: recently added | GET | `/v1/me/library/recently-added?limit=10` | 200 | 1.6 | 1.5 | 10 | HTTP/1.0 |  |
| me: recommendations | GET | `/v1/me/recommendations?limit=10` | 200 | 1.0 | 0.7 | 1 | HTTP/1.0 |  |
| me: recently played | GET | `/v1/me/recent/played?limit=10` | 200 | 1.0 | 1.7 | 5 | HTTP/1.0 |  |
| me: recently played tracks | GET | `/v1/me/recent/played/tracks?limit=10&types=songs,library-songs` | 200 | 0.9 | 1.7 | 5 | HTTP/1.0 |  |
| me: recent radio stations | GET | `/v1/me/recent/radio-stations?limit=10` | 200 | 0.9 | 1.7 | 5 | HTTP/1.0 |  |
| me: heavy rotation | GET | `/v1/me/history/heavy-rotation?limit=10` | 200 | 1.1 | 1.7 | 5 | HTTP/1.0 |  |
| me: rating of a catalog song | GET | `/v1/me/ratings/songs?ids=1000000000` | 404 | 0.8 | 0.1 | 0 | HTTP/1.0 | 40400 Resource Not Found |
| write: rating before | GET | `/v1/me/ratings/songs/1000000000` | 404 | 0.9 | 0.1 | 0 | HTTP/1.0 | 40400 Resource Not Found |
| write: love song | PUT | `/v1/me/ratings/songs/1000000000` | 200 | 0.9 | 0.1 | 1 | HTTP/1.0 |  |
| write: rating after love | GET | `/v1/me/ratings/songs/1000000000` | 200 | 0.8 | 0.1 | 1 | HTTP/1.0 |  |
| write: remove rating (restore) | DELETE | `/v1/me/ratings/songs/1000000000` | 204 | 0.7 | 0.0 | 0 | HTTP/1.0 |  |
| write: rating after restore | GET | `/v1/me/ratings/songs/1000000000` | 404 | 0.9 | 0.1 | 0 | HTTP/1.0 | 40400 Resource Not Found |
| write: add to library (already there) | POST | `/v1/me/library?ids[songs]=1000000000` | 202 | 0.8 | 0.0 | 0 | HTTP/1.0 |  |
| write: create playlist | POST | `/v1/me/library/playlists` | 201 | 0.9 | 0.2 | 1 | HTTP/1.0 |  |
| write: add track to playlist | POST | `/v1/me/library/playlists/{library-id}/tracks` | 204 | 0.7 | 0.0 | 0 | HTTP/1.0 |  |

Library ids and library search terms are redacted. Raw responses (your library) are only in results/private/api/.
