<script lang="ts">
  import SelectionBox from '../../../shared/ui/SelectionBox.svelte'
  import { iconPath as assetIconPath, formatSize, formatItems } from '../utils'
  import { iconPath as iconPathById } from '../helpers/icons'
  import BrowseyIcon from '@/shared/icons/BrowseyIcon.svelte'
  import { tooltip } from '@/shared/ui/tooltip'
  import type { Entry } from '../model/types'
  import { fullNameTooltip } from '../helpers/fullNameTooltip'
  import EntryFolder from './EntryFolder.svelte'
  import { entryFolder, entryLocation, entryNameParts } from './entryLabels'
  import { createThumbnailLoader } from '../thumbnailLoader'
  import { onDestroy } from 'svelte'
  import { convertFileSrc } from '@/shared/lib/tauri'

  export let currentPath = ''
  export let loading = false
  export let emptyMessage = 'No items here.'
  export let searchMode = false
  export let filterValue = ''
  export let videoThumbs = true
  export let cloudThumbs = false
  export let thumbnailsEnabled = true
  export let thumbnailRefreshToken = 0
  export let gridThumbSize = 96
  export let gridCardWidth = 126
  export let gridRowHeight = 132
  const thumbnailPixels = (size: number) => Math.min(512, Math.ceil(size * (window.devicePixelRatio || 1)))

  const thumbLoader = createThumbnailLoader({
    maxConcurrent: 3,
    maxDim: thumbnailPixels(gridThumbSize),
    resizeDebounceMs: 150,
    initialGeneration: currentPath,
    allowVideos: videoThumbs && thumbnailsEnabled,
    allowCloudThumbs: cloudThumbs && thumbnailsEnabled,
  })
  let thumbMap = new Map<string, string>()
  const unsubThumbs = thumbLoader.subscribe((m) => {
    thumbMap = m
  })
  $: thumbLoader.setMaxDim(thumbnailPixels(gridThumbSize))

  let lastPath = currentPath
  $: if (currentPath !== lastPath) {
    thumbLoader.reset(currentPath)
    lastPath = currentPath
  }

  let lastVideoThumbs = videoThumbs
  $: if (videoThumbs !== lastVideoThumbs) {
    thumbLoader.setAllowVideos(videoThumbs && thumbnailsEnabled)
    thumbLoader.reset(`${currentPath}-vthumbs-${videoThumbs ? 'on' : 'off'}`)
    lastVideoThumbs = videoThumbs
  }

  let lastCloudThumbs = cloudThumbs
  $: if (cloudThumbs !== lastCloudThumbs) {
    thumbLoader.setAllowCloudThumbs(cloudThumbs && thumbnailsEnabled)
    thumbLoader.reset(`${currentPath}-cthumbs-${cloudThumbs ? 'on' : 'off'}`)
    lastCloudThumbs = cloudThumbs
  }

  let lastThumbnailsEnabled = thumbnailsEnabled
  $: if (thumbnailsEnabled !== lastThumbnailsEnabled) {
    thumbLoader.setAllowVideos(videoThumbs && thumbnailsEnabled)
    thumbLoader.setAllowCloudThumbs(cloudThumbs && thumbnailsEnabled)
    thumbLoader.reset(`${currentPath}-thumbs-${thumbnailsEnabled ? 'on' : 'off'}`)
    lastThumbnailsEnabled = thumbnailsEnabled
  }

  let lastThumbnailRefreshToken = thumbnailRefreshToken
  $: if (thumbnailRefreshToken !== lastThumbnailRefreshToken) {
    thumbLoader.reset(`${currentPath}-thumb-refresh-${thumbnailRefreshToken}`)
    lastThumbnailRefreshToken = thumbnailRefreshToken
  }

  onDestroy(() => {
    unsubThumbs()
    thumbLoader.destroy()
  })

  export let entries: Entry[] = []
  export let visibleEntries: Entry[] = []
  export let start = 0
  export let offsetY = 0
  export let totalHeight = 0
  export let rowsEl: HTMLDivElement | null = null
  export let selected: Set<string> = new Set()
  export let clipboardMode: 'copy' | 'cut' = 'copy'
  export let clipboardPaths: Set<string> = new Set()
  export let isHidden: (entry: Entry) => boolean = () => false
  export let onWheel: (event: WheelEvent) => void = () => {}
  export let selectionActive = false
  export let selectionRect: { x: number; y: number; width: number; height: number } = {
    x: 0,
    y: 0,
    width: 0,
    height: 0,
  }
  export let onRowClick: (entry: Entry, index: number, event: MouseEvent) => void = () => {}
  export let onContextMenu: (entry: Entry, event: MouseEvent) => void = () => {}
  export let onRowDragStart: (entry: Entry, event: DragEvent) => void = () => {}
  export let onRowDragEnd: (event: DragEvent) => void = () => {}
  export let onRowDragEnter: (entry: Entry, event: DragEvent) => void = () => {}
  export let onRowDragOver: (entry: Entry, event: DragEvent) => void = () => {}
  export let onRowDrop: (entry: Entry, event: DragEvent) => void = () => {}
  export let onRowDragLeave: (entry: Entry, event: DragEvent) => void = () => {}
  export let dragTargetPath: string | null = null
  export let dragAllowed = false
  export let dragging = false
  export let onRowsContextMenu: (event: MouseEvent) => void = () => {}
  export let onRowsClick: (event: MouseEvent) => void = () => {}
  export let onRowsMousedown: (event: MouseEvent) => void = () => {}
  export let onRowsScroll: (event: Event) => void = () => {}
  export let onRowsKeydown: (event: KeyboardEvent) => void = () => {}

  const readOnlyIcon = assetIconPath('status/eye-svgrepo-com.svg')
  const lockIcon = assetIconPath('status/padlock.svg')

  $: folderContext = { currentPath, searchMode, query: filterValue }

  // A click in the empty area focuses the grid, but only keyboard focus is worth a ring around it.
  let pointerFocus = false

  const describe = (entry: Entry, folder: string | null) => {
    const parts = [folder === null ? entry.name : entryLocation(entry)]
    if (entry.kind === 'file' && entry.size !== null && entry.size !== undefined) {
      parts.push(formatSize(entry.size))
    } else if (entry.kind === 'dir' && entry.items !== null && entry.items !== undefined) {
      const items = formatItems(entry.items)
      if (items) parts.push(items)
    }
    return parts.join(' • ')
  }

  const observeThumb = (node: Element, payload: { entry: Entry; thumbnailsEnabled: boolean }) => {
    let binding: ReturnType<typeof thumbLoader.observe> | null = null
    let previous = payload
    const revision = (entry: Entry) => entry.modified == null && entry.size == null
      ? undefined : JSON.stringify([entry.modified, entry.size])

    const bind = (next: { entry: Entry; thumbnailsEnabled: boolean }) => {
      binding?.destroy()
      binding = null
      if (next.thumbnailsEnabled && next.entry.kind === 'file') {
        binding = thumbLoader.observe(node, next.entry.path, revision(next.entry))
      }
    }

    bind(payload)

    return {
      update(next: { entry: Entry; thumbnailsEnabled: boolean }) {
        if (next.entry.path === previous.entry.path && next.thumbnailsEnabled === previous.thumbnailsEnabled
          && next.entry.kind === previous.entry.kind) {
          binding?.update(next.entry.path, revision(next.entry))
        } else {
          bind(next)
        }
        previous = next
      },
      destroy() {
        binding?.destroy()
      },
    }
  }
</script>

<section class="grid-container" style={`--grid-thumb-size:${gridThumbSize}px;--grid-card-width:${gridCardWidth}px;--grid-row-height:${gridRowHeight}px`}>
  <!-- Focusable collection owns file navigation/selection; its children are buttons, not table rows. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex a11y_no_noninteractive_element_interactions -->
  <div
    class="grid"
    class:pointer-focus={pointerFocus}
    data-drop-background
    data-drop-scroll
    role="group"
    aria-label="File grid"
    tabindex="0"
    bind:this={rowsEl}
    style="user-select:none"
    on:scroll={onRowsScroll}
    on:wheel|nonpassive={onWheel}
    on:contextmenu={onRowsContextMenu}
    on:click={onRowsClick}
    on:focusout={() => { pointerFocus = false }}
    on:mousedown={(event) => {
      onRowsMousedown(event)
      pointerFocus = true
    }}
    on:keydown={(event) => {
      pointerFocus = false
      onRowsKeydown(event)
    }}
  >
    {#if entries.length === 0}
      {#if !loading}<div class="muted">{emptyMessage}</div>{/if}
    {:else}
      <div class="spacer" style={`height:${totalHeight}px`}>
        <div class="grid-viewport" style={`top:${offsetY}px;`}>
          {#each visibleEntries as entry, i (entry.path)}
            {@const name = entryNameParts(entry)}
            {@const folder = entryFolder(entry, folderContext)}
            <button
              use:observeThumb={{ entry, thumbnailsEnabled }}
              class="card"
              class:dragging={dragging}
              class:selected={selected.has(entry.path)}
              class:cut={clipboardMode === 'cut' && clipboardPaths.has(entry.path)}
              class:hidden={isHidden(entry)}
              class:drop-target={dragTargetPath === entry.path}
              class:drop-blocked={dragTargetPath === entry.path && !dragAllowed}
              type="button"
              aria-pressed={selected.has(entry.path)}
              data-index={start + i}
              data-path={entry.path}
              data-drop-path={entry.kind === 'dir' ? entry.path : ''}
              draggable="true"
              on:click={(event) => onRowClick(entry, start + i, event)}
              on:contextmenu={(event) => {
                event.preventDefault()
                event.stopPropagation()
                onContextMenu(entry, event)
              }}
              on:dragstart={(event) => onRowDragStart(entry, event)}
              on:dragend={onRowDragEnd}
              on:dragenter|preventDefault={(event) => onRowDragEnter(entry, event)}
              on:dragover|preventDefault={(event) => onRowDragOver(entry, event)}
              on:dragleave={(event) => onRowDragLeave(entry, event)}
              on:drop|preventDefault={(event) => onRowDrop(entry, event)}
            >
              <div class="badges">
                {#if entry.readDenied}
                  <span class="badge-icon" use:fullNameTooltip={'No read permission'}>
                    <BrowseyIcon src={lockIcon} label="No read permission" />
                  </span>
                {/if}
                {#if entry.readOnly}
                  <span class="badge-icon" use:fullNameTooltip={'Read-only'}>
                    <BrowseyIcon src={readOnlyIcon} label="Read-only" />
                  </span>
                {/if}
              </div>
              {#if thumbnailsEnabled && thumbMap.has(entry.path)}
                <img
                  class="icon"
                  src={convertFileSrc(thumbMap.get(entry.path) || '')}
                  alt=""
                  draggable="false"
                  on:error={() => {
                    thumbLoader.drop(entry.path)
                  }}
                />
              {:else}
                <BrowseyIcon className="icon" src={iconPathById(entry.iconId)} />
              {/if}
              <div
                class="name"
                class:with-folder={folder !== null}
                use:tooltip={{ content: () => describe(entry, folder), focusOwner: '.card' }}
              ><span class="lines" data-ending={`…${name.extension}`}><span class="stem">{name.stem}</span><span class="extension">{name.extension}</span></span></div>
              {#if folder !== null}<EntryFolder path={folder} />{/if}
            </button>
          {/each}
        </div>
      </div>
    {/if}
    <SelectionBox active={selectionActive} rect={selectionRect} />
  </div>
</section>

<style>
  .grid-container {
    flex: 1;
    min-height: 0;
    overflow: hidden;
    padding: 0;
  }

  .grid {
    display: block;
    width: 100%;
    height: 100%;
    overflow-y: auto;
    overflow-x: hidden;
    overscroll-behavior-y: contain;
    /* The virtualizer keeps the place when the columns change; the browser must not add to that. */
    overflow-anchor: none;
    min-height: 0;
    direction: ltr;
    position: relative;
    isolation: isolate;
    user-select: none;
    cursor: default;
    padding: 20px 20px 32px;
    box-sizing: border-box;
    scrollbar-gutter: stable;
  }

  .grid:focus-visible {
    outline: var(--focus-ring-width) solid var(--focus-ring-color);
    outline-offset: calc(-1 * var(--focus-ring-width));
  }

  .grid.pointer-focus {
    outline: none;
  }

  .spacer {
    position: relative;
    width: 100%;
  }

  .grid-viewport {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    display: grid;
    grid-template-columns: repeat(auto-fill, var(--grid-card-width));
    grid-auto-rows: var(--grid-row-height);
    gap: var(--grid-gap);
    justify-content: start;
    align-content: start;
    width: 100%;
  }

  .muted {
    color: var(--fg-muted);
    grid-column: 1 / -1;
    text-align: center;
    padding: 20px 0;
  }

  .card {
    --card-fill: transparent;
    width: 100%;
    height: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: flex-start;
    gap: 2px;
    padding: 8px 6px;
    background: var(--card-fill);
    border: 1px solid transparent;
    border-radius: 0;
    text-align: center;
    cursor: default;
    color: var(--fg);
    font-size: var(--font-size-base);
    font-weight: var(--font-weight-base);
    position: relative;
    overflow: hidden;
    transition: none;
  }

  .card:hover {
    --card-fill: var(--bg-hover);
    z-index: 1;
  }

  :global(.is-scrolling) .card:hover:not(.selected):not(.drop-target) {
    --card-fill: transparent;
    z-index: auto;
  }

  .card.selected {
    --card-fill: var(--selection-fill);
    border-color: transparent;
    box-shadow: none;
  }

  /* The fill alone is hard to tell from other cards here. */
  :global([data-high-contrast='true']) .card.selected {
    border-color: var(--selection-border);
  }

  .card.cut {
    opacity: 0.55;
  }

  .card.drop-target {
    --card-fill: var(--drop-allowed-bg);
    border-color: var(--drop-allowed-border);
    box-shadow: var(--drop-allowed-shadow);
  }

  .card.drop-target.drop-blocked {
    --card-fill: var(--drop-blocked-bg);
    border-color: var(--drop-blocked-border);
    box-shadow: var(--drop-blocked-shadow);
  }

  .card.hidden {
    opacity: 0.55;
  }

  .card:focus-visible {
    outline-offset: calc(-1 * var(--focus-ring-width));
  }

  .card :global(.icon) {
    width: var(--grid-thumb-size);
    height: var(--grid-thumb-size);
    object-fit: contain;
    display: block;
  }

  .badges {
    position: absolute;
    top: 4px;
    right: 4px;
    display: inline-flex;
    gap: 2px;
    flex-direction: column;
    align-items: flex-end;
  }

  .badge-icon {
    width: 16px;
    height: 16px;
    display: inline-block;
    flex-shrink: 0;
  }

  .name {
    --lines: 3;
    flex-shrink: 0;
    font-weight: var(--font-weight-base);
    color: var(--fg-strong);
    line-height: 1.3;
    max-height: calc(1.3em * var(--lines));
    overflow: hidden;
    width: 100%;
    text-align: center;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .name.with-folder {
    --lines: 2;
  }

  .lines {
    display: block;
    position: relative;
  }

  /* An ordinary ellipsis would hide the extension of a long name. This one covers the end of the last
     line with "….ext" once the text (100%) is taller than the label, and is out of sight above it
     otherwise. */
  .lines::after {
    content: attr(data-ending);
    position: absolute;
    right: 0;
    top: min(1.3em * (var(--lines) - 1), (100% - 1.3em * var(--lines)) * 10 - 6em);
    padding-left: 0.6em;
    background:
      linear-gradient(to right, transparent, var(--card-fill) 0.6em),
      linear-gradient(to right, transparent, var(--bg) 0.6em);
  }

  .card :global(.folder) {
    flex-shrink: 0;
    max-width: 100%;
    line-height: 1.3;
  }

  .card.dragging * {
    pointer-events: none;
  }

  .card.dragging {
    pointer-events: auto;
  }

</style>
