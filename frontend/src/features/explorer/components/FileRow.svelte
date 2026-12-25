<script lang="ts">
  import { iconPath as assetIconPath } from '../utils'
  import { iconPath as iconPathById } from '../helpers/icons'
  import BrowseyIcon from '@/shared/icons/BrowseyIcon.svelte'
  import { tooltip } from '@/shared/ui/tooltip'
  import { visibleText } from '@/shared/ui/visibleText'
  import { fullNameTooltip } from '../helpers/fullNameTooltip'
  import EntryFolder from './EntryFolder.svelte'
  import { entryLocation, entryNameParts } from './entryLabels'
  import type { Entry } from '../model/types'

  const readOnlyIcon = assetIconPath('status/eye-svgrepo-com.svg')
  const lockIcon = assetIconPath('status/padlock.svg')

  export let entry: Entry
  export let index = 0
  export let gridTemplate = ''
  export let hidden = false
  export let selected = false
  /** The folder to show beside the name, in views that collect items from several folders. */
  export let folder: string | null = null
  export let formatSize: (size?: number | null) => string = () => ''
  export let formatItems: (count?: number | null) => string = () => ''
  export let onOpen: (entry: Entry) => void = () => {}
  export let onClick: (event: MouseEvent) => void = () => {}
  export let onToggleStar: (entry: Entry) => void = () => {}
  export let onContextMenu: (event: MouseEvent) => void = () => {}
  export let onDragStart: (event: DragEvent) => void = () => {}
  export let onDragEnd: (event: DragEvent) => void = () => {}
  export let onDragOverRow: (event: DragEvent) => void = () => {}
  export let onDragEnterRow: (event: DragEvent) => void = () => {}
  export let onDropRow: (event: DragEvent) => void = () => {}
  export let onDragLeaveRow: (event: DragEvent) => void = () => {}
  export let dropActive = false
  export let dropAllowed = false
  export let cutting = false
  export let dragging = false

  let stemEl: HTMLElement | null = null
  $: name = entryNameParts(entry)
  const fullName = () => {
    if (folder !== null) return entryLocation(entry)
    return stemEl && stemEl.scrollWidth > stemEl.clientWidth ? entry.name : ''
  }
</script>

<button
  class="row"
  class:dragging={dragging}
  data-index={index}
  data-path={entry.path}
  data-drop-path={entry.kind === 'dir' ? entry.path : ''}
  style={`grid-template-columns:${gridTemplate};`}
  class:hidden={hidden}
  class:selected={selected}
  class:cut={cutting}
  class:drop-target={dropActive}
  class:drop-blocked={dropActive && !dropAllowed}
  type="button"
  aria-pressed={selected}
  draggable="true"
  on:keydown={(e) => {
    if (e.key === 'Enter') {
      e.preventDefault()
      e.stopPropagation()
      onOpen(entry)
    }
  }}
  on:click={onClick}
  on:contextmenu={(event) => {
    event.preventDefault()
    event.stopPropagation()
    const target = event.currentTarget as HTMLElement
    target.focus()
    onContextMenu(event)
  }}
  on:dragstart={onDragStart}
  on:dragend={onDragEnd}
  on:dragenter|preventDefault={onDragEnterRow}
  on:dragover|preventDefault={onDragOverRow}
  on:dragleave={onDragLeaveRow}
  on:drop|preventDefault={onDropRow}
>
  <div class="col-name">
    <BrowseyIcon className="icon" src={iconPathById(entry.iconId)} />
    <span class="name" use:tooltip={{ content: fullName, focusOwner: '.row' }}>
      <span class="stem" bind:this={stemEl}>{name.stem}</span>{#if name.extension}<span class="extension">{name.extension}</span>{/if}
      {#if entry.readDenied}
        <span class="ro-icon" use:fullNameTooltip={'No read permission'}>
          <BrowseyIcon src={lockIcon} label="No read permission" />
        </span>
      {/if}
      {#if entry.readOnly}
        <span class="ro-icon" use:fullNameTooltip={'Read-only'}>
          <BrowseyIcon src={readOnlyIcon} label="Read-only" />
        </span>
      {/if}
    </span>
    {#if folder !== null}<EntryFolder path={folder} />{/if}
  </div>
  <div class="col-type">
    {entry.kind === 'dir'
      ? 'Folder'
      : entry.kind === 'link'
        ? 'Link'
        : entry.ext && entry.ext.length > 0
          ? `.${visibleText(entry.ext)}`
          : 'File'}
  </div>
  <div class="col-modified">
    {#if entry.modified}
      {#if entry.modified.includes(' ')}
        <span class="mod-date">{entry.modified.split(' ')[0]}</span>
        <span class="mod-time">{entry.modified.slice(entry.modified.indexOf(' ') + 1)}</span>
      {:else}
        {entry.modified}
      {/if}
    {:else}
      —
    {/if}
  </div>
  <div class="col-size">
    {entry.kind === 'file'
      ? formatSize(entry.size)
      : entry.kind === 'dir'
        ? formatItems(entry.items)
        : ''}
  </div>
  <div class="col-star">
    <span
      class="star-btn"
      class:starred={entry.starred}
      role="button"
      tabindex="0"
      aria-label={entry.starred ? 'Unstar' : 'Star'}
      on:click={(e) => {
        e.stopPropagation()
        onToggleStar(entry)
      }}
      on:keydown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault()
          e.stopPropagation()
          onToggleStar(entry)
        }
      }}
    >
      <span class="star-glyph">{entry.starred ? '★' : '☆'}</span>
    </span>
  </div>
</button>

<style>
  .row {
    display: grid;
    gap: var(--list-header-gap);
    align-items: center;
    padding:
      var(--row-padding-y)
      var(--list-header-padding-right)
      var(--row-padding-y)
      var(--list-header-padding-left);
    height: var(--row-height);
    min-height: var(--row-height);
    transition: none;
    cursor: default;
    box-sizing: border-box;
    border: 1px solid transparent;
    background: transparent;
    width: max-content;
    text-align: left;
    border-radius: 0;
    box-shadow: none;
    font-size: var(--row-font-size, var(--font-size-base));
    font-weight: var(--font-weight-base);
  }

  .row:hover {
    background: var(--bg-hover);
    transform: none !important;
    box-shadow: none !important;
  }

  :global(.is-scrolling) .row:hover:not(.selected):not(.drop-target) {
    background: transparent;
  }

  .row.hidden {
    opacity: 0.55;
  }

  .row.selected {
    background: var(--selection-fill);
    border-color: transparent;
    box-shadow: none;
  }

  /* The fill alone is hard to tell from other rows here. */
  :global([data-high-contrast='true']) .row.selected {
    border-color: var(--selection-border);
  }

  .row.cut {
    opacity: 0.55;
  }

  .row.dragging * {
    pointer-events: none;
  }

  .row.dragging {
    pointer-events: auto;
  }

  .row.drop-target {
    background: var(--drop-allowed-bg);
    border-color: var(--drop-allowed-border);
    box-shadow: none;
    position: relative;
  }

  .row.drop-target.drop-blocked {
    background: var(--drop-blocked-bg);
    border-color: var(--drop-blocked-border);
    box-shadow: none;
  }

  /* Inside the row: the list clips what is drawn outside its first and last row. */
  .row:focus-visible {
    outline-offset: calc(-1 * var(--focus-ring-width));
  }

  .col-name {
    display: flex;
    align-items: center;
    gap: 10px;
    color: var(--fg-strong);
    overflow: hidden;
    min-width: 200px;
  }

  .col-name :global(.icon) {
    width: var(--list-icon-size, var(--icon-size));
    height: var(--list-icon-size, var(--icon-size));
    object-fit: contain;
  }

  .name {
    display: flex;
    align-items: center;
    min-width: 0;
    white-space: pre;
  }

  .stem {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .extension {
    flex-shrink: 0;
  }

  /* The name gives way to the folder, but keeps the larger part of the column. */
  .col-name :global(.folder) {
    flex: 0 0 auto;
    max-width: 45%;
  }

  .ro-icon {
    width: 18px;
    height: 18px;
    display: inline-block;
    flex-shrink: 0;
    margin-left: 8px;
  }

  /* pull lock + eye closer together */
  .name .ro-icon + .ro-icon {
    margin-left: 4px;
  }

  .col-type,
  .col-modified,
  .col-size {
    color: var(--fg-muted);
    text-align: left;
    min-width: 100px;
  }

  .col-size {
    font-weight: var(--font-weight-base);
    text-align: right;
    padding-right: var(--list-size-padding-right);
    box-sizing: border-box;
    min-width: 60px;
  }

  .col-modified {
    min-width: 100px;
    display: flex;
    align-items: center;
    gap: 4px;
    justify-content: space-between;
  }

  .mod-time {
    font-size: var(--font-size-small);
    line-height: 1.2;
    text-align: right;
    flex-shrink: 0;
  }

  .col-star {
    color: var(--fg-muted);
    text-align: left;
    min-width: 25px;
    display: flex;
    justify-content: flex-start;
  }

  .star-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    border: none;
    border-radius: 0;
    background: transparent;
    color: var(--fg-muted);
    padding: 0px;
    cursor: pointer;
    font-size: 16px;
    line-height: 1;
    transform-origin: center center;
    transition: color 240ms ease, transform 140ms ease;
  }

  .star-glyph {
    display: inline-flex;
    align-items: center;
    justify-content: flex-start;
    width: 100%;
    height: 100%;
    transform-origin: center center;
    opacity: 0.55;
    transition: opacity 240ms ease;
  }

  .star-btn:hover {
    color: var(--fg-strong);
  }

  .star-btn:focus-visible {
    outline: var(--focus-ring-width) solid var(--focus-ring-color);
    outline-offset: var(--focus-ring-offset);
    border-radius: 0;
  }

  .star-btn.starred {
    color: var(--accent-warning);
  }

  .star-btn.starred .star-glyph {
    opacity: 1;
  }

</style>
