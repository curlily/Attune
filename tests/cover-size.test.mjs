import assert from "node:assert/strict";
import { test } from "node:test";
import { coverAt } from "../src/lib/coverSize.ts";

test("TIDAL covers pick the next size its server has", () => {
  const url = "https://resources.tidal.com/images/ab/cd/ef/160x160.jpg";
  assert.equal(coverAt(url, 900), "https://resources.tidal.com/images/ab/cd/ef/1280x1280.jpg");
  assert.equal(coverAt(url, 300), "https://resources.tidal.com/images/ab/cd/ef/320x320.jpg");
  assert.equal(coverAt(url, 5000), "https://resources.tidal.com/images/ab/cd/ef/1280x1280.jpg");
});

test("Spotify covers swap their size code", () => {
  const url = "https://i.scdn.co/image/ab67616d00004851abcdef";
  assert.equal(coverAt(url, 900), "https://i.scdn.co/image/ab67616d0000b273abcdef");
  assert.equal(coverAt(url, 200), "https://i.scdn.co/image/ab67616d00001e02abcdef");
  // Not an album image: left alone.
  const artist = "https://i.scdn.co/image/ab6761610000e5ebabcdef";
  assert.equal(coverAt(artist, 900), artist);
});

test("YouTube Music and Apple Music covers take the size in the URL", () => {
  assert.equal(
    coverAt("https://lh3.googleusercontent.com/abc=w60-h60-l90-rj", 920),
    "https://lh3.googleusercontent.com/abc=w920-h920-l90-rj",
  );
  assert.equal(
    coverAt("https://is1-ssl.mzstatic.com/image/thumb/x/600x600bb.jpg", 920),
    "https://is1-ssl.mzstatic.com/image/thumb/x/920x920bb.jpg",
  );
});

test("Deezer covers take the size in the URL", () => {
  const url = "https://cdn-images.dzcdn.net/images/cover/5718f7c81c27e0b2417e2a4c45224f8a/500x500-000000-80-0-0.jpg";
  assert.equal(coverAt(url, 920), url.replace("500x500", "920x920"));
  assert.equal(coverAt(url, 5000), url.replace("500x500", "1900x1900"));
});

test("other URLs are left as they are", () => {
  assert.equal(coverAt("data:image/png;base64,AAAA", 900), "data:image/png;base64,AAAA");
});
