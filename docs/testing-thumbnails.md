# Thumbnail responsiveness

## Automated checks

```sh
npm --prefix frontend test -- src/features/explorer/thumbnailLoader.test.ts
npm --prefix frontend run test:e2e -- thumbnails.e2e.ts
npm --prefix frontend run test:e2e -- zoom.e2e.ts
cargo test commands::thumbnails:: -- --nocapture
```

These checks use synthetic images, temporary cache directories and mocked browser
requests. They do not modify or delete phone files. Coverage includes:

- visible-before-prefetch scheduling, removal of stale queued cards, cancellation
  on navigation and scrolling, bounded video concurrency and overload retries;
- reuse on remount, source-revision invalidation, negative caching and stale
  A/B/A replies;
- a cache with more than 2,000 entries, byte-budget eviction, last-use timestamps
  and protection of temporary output files;
- timeout of a simulated blocked worker while its semaphore permit remains held;
- JPEG generation, cache dimensions, cancellation and terminal decode timeouts;
- metadata validation without opening original file contents, retaining symlink
  rejection.

PSD fixtures cover embedded JPEG and raw RGB previews, legacy BGR channel order,
resource padding and modern-preview precedence, malformed/truncated resources,
preview allocation limits, cancellation/deadlines, skipping unrelated metadata,
and shared PNG generation/cache dimensions for a large sparse local PSD.
Composite fallback fixtures cover 8/16-bit RGB and grayscale, raw and PackBits
RLE data, explicit transparency versus auxiliary masks, malformed/truncated
rows, layer-section bounds and pixel-allocation limits. An optional read-only
source check generates a PNG from an explicitly supplied real PSD:

```sh
BROWSEY_PSD_TEST_FILE=/path/to/owned.psd cargo test --locked supplied_psd_generates_a_real_thumbnail -- --ignored --nocapture
```

The synthetic JPEG test prints cold generation and warm cache-lookup timings.
These are diagnostic samples, not a before/after benchmark or an MTP speed claim.

## Desktop / MTP acceptance and measurement

Start the installed app with request timing enabled (no filenames are included in
these completion records):

```sh
RUST_LOG=browsey::commands::thumbnails=debug browsey
```

The app log is normally `~/.local/share/browsey/logs/browsey.log`. Each
`thumbnail request completed` event includes source kind (`local`, `gvfs`,
`cloud`), elapsed milliseconds, cache hit, success and error code.

Measure local storage and an unlocked MTP phone separately. Use the same folder,
window size, sort and visible cards for comparisons. Record time to first image
and to a complete visible screen; separate cold misses from warm cache hits.
Use a new fixture folder for a cold sample rather than deleting the user's cache.
Repeat several times and report median and slow-tail latency, not a single sample.

1. Open a folder containing photos, videos and non-media files. Visible photos
   should load before prefetched cards; non-media files should keep their icons.
2. Scroll several screens down and back. Completed cards should not request new
   thumbnails unless their size/mtime revision changed.
3. Change folders while thumbnails are pending. New cards must not wait for the
   frontend slots of the previous folder, and old replies must not replace them.
4. Return to a previously visited folder. A disk-cache hit still validates source
   metadata and paths, but does not open/decode the original file. This deliberately
   does not trust frontend metadata as filesystem authorization.
5. Toggle video/cloud thumbnails, clear the thumbnail cache through Settings, and
   confirm currently visible cards reload appropriately.
6. Disconnect the phone during loading, then browse a local folder. Remote jobs
   must not consume all local worker capacity. Reconnect and revisit the folder.

## Limits and guarantees

Ctrl + wheel over the file listing uses five grid sizes: 64, 96, 128, 160 and
192 CSS pixels. Zooming in from list enters the smallest grid; zooming out below
64 returns to list. Ordinary view switching opens the current grid size (96 by
default). Zoom is window-local and survives directory changes, not app restarts.
Small trackpad deltas accumulate, with burst throttling. The browser's page zoom
is prevented in the file view. Density changes retain zoom and selection.
The centre entry anchors layout changes; thumbnail requests use the display size
times device pixel ratio, capped at 512. Existing previews remain visible while
larger replacements load, and zooming out reuses higher-resolution previews.

The cache is byte-budgeted (at least 4 KiB charged per entry), not capped at 2,000
files. Cache-file mtime tracks use, coalesced to once per minute. Trimming runs in
the background periodically; the budget is a soft limit during active generation.
New images are published by rename only after generation has completed.

PSD thumbnails use the embedded Photoshop preview (resource 1036, or legacy
resource 1033 when the modern preview is absent). JPEG and raw RGB previews are
supported. When embedded previews are absent, the saved composite bitmap is
decoded for 8/16-bit RGB or grayscale PSDs with raw or RLE compression. Layers
are skipped rather than rendered. The composite must fit within 64 MiB of RGBA
pixels and the existing 20,000-pixel per-side limit. Extra mask channels are
not interpreted as transparency; a negative primary layer count explicitly
identifies a composite transparency channel. ZIP compression, other color
modes and 32-bit composites remain unsupported. Missing, unsupported or invalid
image data leave the picture icon visible. Embedded preview resolution depends
on what the file contains. Local PSDs can exceed the normal
50 MiB image-file limit because unrelated sections are skipped with seeks;
encoded preview data and decoded row storage are each limited to 16 MiB, with
preview dimensions capped at 4096 per side. Cloud PSDs use the existing full-file
materialization flow and retain its known-size and 50 MiB download guards. The
existing cloud-thumbnail setting also controls PSDs. PSB is not supported.

Requests have a total budget of 10 s locally, 12 s on GVfs and 30 s for cloud
sources, including preparation. Raster decoders also retain their shorter codec
budgets. Timeout/cancellation is checked during reads and between stages; JPEG
fallback is reserved for unsupported scaled-decoder pixel formats, not timeouts.
FFmpeg children are killed and reaped on cancellation/deadline.

PDF and SVG files are rendered in helper processes with memory and CPU limits.
They are killed at the deadline and end together with Browsey. All raster decoders
share one memory budget; larger images get no thumbnail.

A blocking OS/GVfs call or a raster decoder cannot always be forcibly interrupted.
The caller still receives a bounded response (25 ms polling
granularity), but the worker retains its permit until it actually finishes.
There are at most eight thumbnail workers, with at most four GVfs/cloud/UNC jobs.
No unbounded replacement decoder pool is created after timeouts.
