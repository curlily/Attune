// Cover art at the size it's shown. A song's cover URL is shared with the
// whole session at a small size (fine for queue rows); every service's
// image server takes the size in the URL, so a big cover asks for a big one.
// Unknown URLs are left as they are.

/** TIDAL serves only these squares. */
const TIDAL_SIZES = [80, 160, 320, 640, 1280];
/** Spotify's album images are picked by a size code in the ID. */
const SPOTIFY_SMALL = /^(https:\/\/i\.scdn\.co\/image\/ab67616d0000)(4851|1e02|b273)/;
/** SoundCloud serves these squares (the "-tNNNxNNN" suffix). */
const SOUNDCLOUD_SIZES = [67, 120, 200, 300, 500];

/** The URL for a cover drawn `px` device pixels wide (at least). */
export function coverAt(url: string, px: number): string {
  const size = Math.ceil(px);

  if (url.startsWith("https://resources.tidal.com/")) {
    const pick = TIDAL_SIZES.find((side) => side >= size) ?? TIDAL_SIZES.at(-1)!;
    return url.replace(/\/\d+x\d+\.jpg$/, `/${pick}x${pick}.jpg`);
  }
  if (SPOTIFY_SMALL.test(url)) {
    // 64, 300, 640 px.
    const code = size <= 64 ? "4851" : size <= 300 ? "1e02" : "b273";
    return url.replace(SPOTIFY_SMALL, `$1${code}`);
  }
  // YouTube Music (Google's image server): "=w60-h60-…" or "=s60…".
  if (/^https:\/\/(lh3\.googleusercontent\.com|yt3\.(ggpht|googleusercontent)\.com)\//.test(url)) {
    return url.replace(/=w\d+-h\d+/, `=w${size}-h${size}`).replace(/=s\d+(?=-|$)/, `=s${size}`);
  }
  // Apple Music: ".../600x600bb.jpg".
  if (/^https:\/\/[^/]*\.mzstatic\.com\//.test(url)) {
    return url.replace(/\/\d+x\d+bb\.(jpg|webp|png)$/, `/${size}x${size}bb.$1`);
  }
  // SoundCloud: ".../artworks-xxx-large.jpg" or "...-t500x500.jpg".
  if (/^https:\/\/[^/]*\.sndcdn\.com\//.test(url)) {
    const pick = SOUNDCLOUD_SIZES.find((side) => side >= size) ?? SOUNDCLOUD_SIZES.at(-1)!;
    return url.replace(/-(?:large|t\d+x\d+)\.(jpg|png)$/, `-t${pick}x${pick}.$1`);
  }
  // Deezer: ".../cover/<id>/500x500-000000-80-0-0.jpg", any size up to 1900.
  if (/^https:\/\/[^/]*\.dzcdn\.net\/images\//.test(url)) {
    const side = Math.min(size, 1900);
    return url.replace(/\/\d+x\d+(-[^/]*\.(?:jpg|png))$/, `/${side}x${side}$1`);
  }
  return url;
}
