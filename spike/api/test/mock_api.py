#!/usr/bin/env python3
"""Local stand-in for the Apple Music API, for testing the API spike's
plumbing (paging, 429 handling, writes, redaction, artwork sizes) without
contacting Apple. Standard library only.

    python3 spike/api/test/mock_api.py 8765 &
    TEMPO_DEV_TOKEN=<any JWT-shaped string> TEMPO_MUSIC_USER_TOKEN=x \
        spike-api --base http://127.0.0.1:8765 --no-proxy --write-tests --yes
    curl http://127.0.0.1:8765/__report   # header checks seen by the mock

Shapes follow Apple's documented response objects; the content is invented.
"""
import gzip
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8765
BASE = f"http://127.0.0.1:{PORT}"
STATE = {"ratings": {}, "playlists": {}, "throttled": False, "violations": [], "requests": 0}


def song(n, sf="de"):
    return {
        "id": str(1000000000 + n),
        "type": "songs",
        "attributes": {
            "name": f"Song {n}",
            "artistName": f"Artist {n}",
            "albumName": f"Album {n}",
            "isrc": f"QZ0000000{n:03d}",
            "durationInMillis": 200000 + n,
            "hasLyrics": True,
            "isAppleDigitalMaster": n % 2 == 0,
            "audioTraits": ["lossless", "lossy-stereo"] + (["hi-res-lossless"] if n % 3 == 0 else []),
            "artwork": {"url": f"{BASE}/art/{{w}}x{{h}}bb.jpg", "width": 3000, "height": 3000},
            "playParams": {"id": str(1000000000 + n), "kind": "song"},
        },
        "relationships": {"artists": {"data": [{"id": "900", "type": "artists"}]}, "albums": {"data": [{"id": str(2000 + n), "type": "albums"}]}},
    }


def album(n):
    attrs = {
        "name": f"Album {n}",
        "artistName": f"Artist {n}",
        "recordLabel": "Label",
        "releaseDate": "2024-01-01",
        "trackCount": 10,
        "artwork": {"url": f"{BASE}/art/{{w}}x{{h}}bb.jpg", "width": 3000, "height": 3000},
        "audioVariants": ["lossless", "lossy-stereo"] + (["dolby-atmos"] if n % 2 == 0 else []) + (["hi-res-lossless"] if n % 4 == 0 else []),
    }
    if n % 3 == 0:
        attrs["editorialNotes"] = {"short": "Short note", "standard": "Longer note"}
    return {"id": str(2000 + n), "type": "albums", "attributes": attrs}


def library_item(kind, n):
    prefix = {"songs": "i", "albums": "l", "playlists": "p", "artists": "r", "music-videos": "i"}[kind]
    attrs = {"name": f"Library {kind} {n}"}
    if kind == "songs":
        attrs.update({"artistName": "A", "albumName": "B", "genreNames": ["Pop"], "durationInMillis": 1000, "playParams": {"id": f"i.SONG{n:05d}", "kind": "song", "isLibrary": True}})
        if n % 2 == 0:
            attrs["playParams"]["catalogId"] = str(1000000000 + n)
    if kind == "albums":
        attrs.update({"dateAdded": "2024-02-01T10:00:00Z", "trackCount": 12})
    if kind == "playlists":
        attrs.update({"canEdit": n == 0, "dateAdded": "2024-02-01T10:00:00Z"})
    item = {"id": f"{prefix}.LIB{kind[:2].upper()}{n:05d}", "type": f"library-{kind}", "attributes": attrs}
    return item


LIBRARY_SIZES = {"songs": 250, "albums": 120, "playlists": 5, "artists": 3, "music-videos": 0}


def jpeg_header(w, h):
    soi = b"\xff\xd8"
    app0 = b"\xff\xe0\x00\x10" + b"JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00"
    sof = b"\xff\xc0\x00\x11\x08" + h.to_bytes(2, "big") + w.to_bytes(2, "big") + b"\x03" + b"\x01\x22\x00\x02\x11\x01\x03\x11\x01"
    return soi + app0 + sof + b"\x00" * 2000 + b"\xff\xd9"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def send_json(self, status, obj, extra=None):
        body = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        if "gzip" in (self.headers.get("Accept-Encoding") or ""):
            body = gzip.compress(body)
            self.send_header("Content-Encoding", "gzip")
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def error(self, status, code, title):
        self.send_json(status, {"errors": [{"status": str(status), "code": code, "title": title}]})

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        return json.loads(self.rfile.read(n) or b"null")

    def route(self, method):
        STATE["requests"] += 1
        u = urlparse(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}
        parts = [p for p in u.path.split("/") if p]
        if u.path == "/__report":
            return self.send_json(200, STATE)
        if parts and parts[0] == "art":
            if self.headers.get("Authorization") or self.headers.get("Music-User-Token"):
                STATE["violations"].append("token sent to the artwork CDN")
            w, h = parts[1].split("bb")[0].split("x")
            body = jpeg_header(int(w), int(h))
            self.send_response(200)
            self.send_header("Content-Type", "image/jpeg")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            return self.wfile.write(body)
        if not (self.headers.get("Authorization") or "").startswith("Bearer "):
            return self.error(401, "40100", "Unauthorized")
        if parts[:2] == ["v1", "me"]:
            if not self.headers.get("Music-User-Token"):
                return self.error(403, "40300", "Forbidden")
            return self.me(method, parts[2:], q)
        if parts[:2] == ["v1", "catalog"]:
            return self.catalog(parts[2], parts[3:], q)
        return self.error(404, "40400", "Resource Not Found")

    def catalog(self, sf, rest, q):
        if rest == ["charts"]:
            if sf != "de" and not STATE["throttled"]:
                STATE["throttled"] = True
                return self.send_json(429, {"errors": [{"code": "42900", "title": "Too Many Requests"}]}, {"Retry-After": "1"})
            offset = 0 if sf == "de" else 5
            res = {"songs": [{"chart": "most-played", "name": "Top Songs", "data": [song(n + offset) for n in range(10)]}]}
            types = q.get("types", "")
            if "albums" in types:
                res["albums"] = [{"chart": "most-played", "name": "Top Albums", "data": [album(n) for n in range(10)]}]
            if "playlists" in types:
                res["playlists"] = [{"chart": "most-played", "name": "Top Playlists", "data": [{"id": "pl.0123456789abcdef", "type": "playlists", "attributes": {"name": "Top 100"}}]}]
            if "music-videos" in types:
                res["music-videos"] = [{"chart": "most-played", "name": "Top Videos", "data": [{"id": "300", "type": "music-videos"}]}]
            return self.send_json(200, {"results": res})
        if rest == ["genres"]:
            return self.send_json(200, {"data": [{"id": "34", "attributes": {"name": "Music"}}, {"id": "14", "attributes": {"name": "Pop"}}]})
        if rest == ["search"]:
            term = q.get("term", "")
            if q.get("types") == "songs":
                # Mapping test: even songs map correctly, odd ones do not.
                n = int(term.split(" ")[1]) if term.startswith("Song ") else 0
                hit = n if n % 2 == 0 else n + 1
                return self.send_json(200, {"results": {"songs": {"data": [song(hit)]}}})
            return self.send_json(200, {"results": {"top": {"data": [song(0)]}, "songs": {"data": [song(n) for n in range(10)]}, "albums": {"data": [album(1)]}, "artists": {"data": [{"id": "900"}]}}})
        if rest == ["search", "hints"]:
            return self.send_json(200, {"results": {"terms": ["love", "lovely", "love story"]}})
        if rest == ["search", "suggestions"]:
            return self.send_json(200, {"results": {"suggestions": [{"kind": "terms", "searchTerm": "love"}, {"kind": "topResults", "content": song(1)}]}})
        if rest == ["songs"]:
            if "filter[isrc]" in q:
                return self.send_json(200, {"data": [song(0)]})
            ids = q.get("ids", "").split(",")
            return self.send_json(200, {"data": [song(int(i) - 1000000000) for i in ids if i]})
        if len(rest) == 2 and rest[0] == "songs":
            return self.send_json(200, {"data": [song(int(rest[1]) - 1000000000)]})
        if len(rest) == 3 and rest[0] == "songs" and rest[2] == "station":
            return self.send_json(200, {"data": [{"id": f"ra.{rest[1]}", "type": "stations"}]})
        if rest == ["albums"]:
            ids = q.get("ids", "").split(",")
            return self.send_json(200, {"data": [album(int(i) - 2000) for i in ids if i]})
        if len(rest) == 4 and rest[0] == "artists" and rest[2] == "view":
            if rest[3] == "featured-playlists":
                return self.error(404, "40400", "Resource Not Found")
            return self.send_json(200, {"data": [album(1), album(2)]})
        if len(rest) == 3 and rest[0] == "artists" and rest[2] == "station":
            return self.send_json(200, {"data": [{"id": "ra.900", "type": "stations"}]})
        if rest == ["stations"]:
            if q.get("filter[featured]") == "apple-music-live-radio":
                return self.send_json(200, {"data": [{"id": "ra.978194965", "type": "stations"}]})
            if q.get("filter[identity]") == "personal":
                return self.send_json(200, {"data": [{"id": "ra.u-personal", "type": "stations"}]})
        return self.error(404, "40400", "Resource Not Found")

    def me(self, method, rest, q):
        if rest == ["storefront"]:
            return self.send_json(200, {"data": [{"id": "de", "type": "storefronts", "attributes": {"defaultLanguageTag": "de-DE"}}]})
        if rest[:1] == ["library"] and len(rest) == 2 and rest[1] in LIBRARY_SIZES and method == "GET":
            kind = rest[1]
            total = LIBRARY_SIZES[kind]
            limit = int(q.get("limit", 25))
            offset = int(q.get("offset", 0))
            items = [library_item(kind, n) for n in range(offset, min(total, offset + limit))]
            if q.get("include") == "catalog":
                for i, it in enumerate(items):
                    it["relationships"] = {"catalog": {"data": [song(i)] if i % 2 == 0 else []}}
            out = {"data": items, "meta": {"total": total}}
            if offset + limit < total:
                out["next"] = f"/v1/me/library/{kind}?offset={offset + limit}"
            return self.send_json(200, out)
        if rest == ["library"] and method == "POST":
            return self.send_json(202, {})
        if rest == ["library", "playlists"] and method == "POST":
            b = self.body()
            pid = f"p.NEWPLAYLIST{len(STATE['playlists']) + 1:04d}"
            STATE["playlists"][pid] = [t["id"] for t in b["relationships"]["tracks"]["data"]]
            return self.send_json(201, {"data": [{"id": pid, "type": "library-playlists", "attributes": b["attributes"]}]})
        if len(rest) == 4 and rest[:2] == ["library", "playlists"] and rest[3] == "tracks":
            pid = rest[2]
            if method == "POST":
                STATE["playlists"].setdefault(pid, []).extend(t["id"] for t in self.body()["data"])
                self.send_response(204)
                self.end_headers()
                return
            tracks = STATE["playlists"].get(pid, ["1000000001", "1000000002", "1000000003"])
            return self.send_json(200, {"data": [song(int(t) - 1000000000) for t in tracks]})
        if rest == ["library", "search"]:
            return self.send_json(200, {"results": {"library-songs": {"data": [library_item("songs", 1)]}}})
        if rest == ["library", "recently-added"]:
            return self.send_json(200, {"data": [library_item("albums", n) for n in range(10)]})
        if rest == ["recommendations"]:
            return self.send_json(200, {"data": [{"id": "6-27s5hU6azhJY", "attributes": {"kind": "music-recommendations"}, "relationships": {"contents": {"data": [album(1), album(2)]}}}]})
        if rest in (["recent", "played"], ["recent", "played", "tracks"], ["recent", "radio-stations"], ["history", "heavy-rotation"]):
            return self.send_json(200, {"data": [album(n) for n in range(5)]})
        if rest == ["ratings", "songs"]:
            ids = q.get("ids", "").split(",")
            found = [{"id": i, "type": "ratings", "attributes": {"value": STATE["ratings"][i]}} for i in ids if i in STATE["ratings"]]
            return self.send_json(200, {"data": found}) if found else self.error(404, "40400", "Resource Not Found")
        if len(rest) == 3 and rest[:2] == ["ratings", "songs"]:
            sid = rest[2]
            if method == "PUT":
                STATE["ratings"][sid] = self.body()["attributes"]["value"]
                return self.send_json(200, {"data": [{"id": sid, "type": "ratings", "attributes": {"value": STATE["ratings"][sid]}}]})
            if method == "DELETE":
                STATE["ratings"].pop(sid, None)
                self.send_response(204)
                self.end_headers()
                return
            if sid in STATE["ratings"]:
                return self.send_json(200, {"data": [{"id": sid, "type": "ratings", "attributes": {"value": STATE["ratings"][sid]}}]})
            return self.error(404, "40400", "Resource Not Found")
        return self.error(404, "40400", "Resource Not Found")

    def do_GET(self):
        self.route("GET")

    def do_POST(self):
        self.route("POST")

    def do_PUT(self):
        self.route("PUT")

    def do_DELETE(self):
        self.route("DELETE")


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
