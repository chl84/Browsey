<script lang="ts">
  import ColumnResizer from '../../../shared/ui/ColumnResizer.svelte'
  import type { Column, SortDirection, SortField } from '../model/types'

  export let cols: Column[] = []
  export let gridTemplate = ''
  export let headerEl: HTMLDivElement | null = null
  export let sortField: SortField = 'name'
  export let sortDirection: SortDirection = 'asc'
  export let ariaSort: (field: SortField) => 'ascending' | 'descending' | 'none' = () => 'none'
  export let onFilterClick: (field: SortField, anchor: DOMRect) => void = () => {}
  export let onFilterContextMenu: (field: SortField, event: MouseEvent) => void = () => {}
  export let filterActive: Record<SortField, boolean> = {
    name: false,
    type: false,
    modified: false,
    size: false,
  }
  export let onChangeSort: (field: SortField) => void = () => {}
  export let onStartResize: (index: number, event: PointerEvent | KeyboardEvent) => void = () => {}

  const hasResizer = (col: Column, index: number) => col.resizable !== false && index < cols.length - 1

  // The resize handle is for the pointer. A tab stop of its own for every column would
  // make the way to the files longer for everyone who uses the keyboard.
  const resizeWithKeys = (col: Column, index: number, event: KeyboardEvent) => {
    if (!event.shiftKey || (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight')) return
    if (hasResizer(col, index)) onStartResize(index, event)
  }

  $: hasActiveFilter =
    (filterActive.name ?? false) ||
    (filterActive.type ?? false) ||
    (filterActive.modified ?? false) ||
    (filterActive.size ?? false)
</script>

<div
  class="header-row"
  class:filter-frame={hasActiveFilter}
  bind:this={headerEl}
  style={`grid-template-columns:${gridTemplate};`}
>
  {#each cols as col, idx}
    <div class="header-cell">
      {#if col.sortable === false}
        <div
          class="header-btn inert"
          class:align-right={col.align === 'right'}
          role="columnheader"
          aria-sort="none"
        >
          {#if col.label}<span>{col.label}</span>{/if}
        </div>
      {:else}
        <div
          class="header-controls"
          class:align-right={col.align === 'right'}
          role="columnheader"
          aria-sort={ariaSort(col.sort)}
        >
          <button
            class="header-btn"
            type="button"
            class:active-sort={sortField === col.sort}
            aria-keyshortcuts={hasResizer(col, idx) ? 'Shift+ArrowLeft Shift+ArrowRight' : undefined}
            on:click={() => onChangeSort(col.sort)}
            on:keydown={(event) => resizeWithKeys(col, idx, event)}
          >
            <span class="header-label" title={col.label}>{col.label}</span>
            <span
              class="sort-icon"
              class:desc={sortField === col.sort && sortDirection === 'desc'}
              class:inactive={sortField !== col.sort}
            >
              ▲
            </span>
          </button>
          <button
            class="filter-btn"
            class:active={filterActive[col.sort] ?? false}
            type="button"
            aria-haspopup="dialog"
            aria-label={`Filter ${col.label}`}
            on:mousedown|preventDefault
            on:click|stopPropagation={(event) => {
              const anchor = (event.currentTarget as Element).getBoundingClientRect()
              onFilterClick(col.sort, anchor)
            }}
            on:contextmenu|preventDefault|stopPropagation={(event) => {
              if (!(filterActive[col.sort] ?? false)) return
              onFilterContextMenu(col.sort, event)
            }}
          >
            <svg class="filter-icon" viewBox="0 0 12 12" aria-hidden="true" focusable="false">
              <path d="M2 3h8L7.2 5.6c-.1.1-.2.3-.2.5V9l-2 .9V6.1c0-.2-.1-.4-.2-.5Z" />
            </svg>
          </button>
        </div>
      {/if}
      {#if hasResizer(col, idx)}
        <ColumnResizer onStart={(e) => onStartResize(idx, e)} />
      {/if}
    </div>
  {/each}
</div>

<style>
  .header-row {
    display: grid;
    gap: var(--list-header-gap);
    padding:
      var(--list-header-padding-y)
      var(--list-header-padding-right)
      var(--list-header-padding-y)
      var(--list-header-padding-left);
    border-top: 1px solid transparent;
    border-bottom: 1px solid var(--border-strong);
    background: var(--bg);
    color: var(--fg-muted);
    font-size: var(--list-header-font-size);
    letter-spacing: 0.02em;
    text-transform: uppercase;
    position: relative;
    flex-shrink: 0;
    width: max-content;
    box-sizing: border-box;
    border-left: 1px solid transparent;
    border-right: 1px solid transparent;
  }

  .header-row.filter-frame {
    border-top-color: var(--filter-active, var(--accent-error-text));
    border-bottom-color: var(--filter-active, var(--accent-error-text));
    border-left-color: var(--filter-active, var(--accent-error-text));
    border-right-color: var(--filter-active, var(--accent-error-text));
  }

  .header-cell {
    display: flex;
    align-items: center;
    position: relative;
    /* ColumnResizer adds a 2px margin: total click-target separation is
       8px in Cozy and 6px in Compact. Keep this independent of label gaps. */
    gap: var(--list-header-resize-gap);
    min-width: 0;
    flex: 1 1 0;
  }

  .header-controls {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
    flex: 1 1 auto;
  }

  .header-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--list-header-cell-gap);
    justify-content: flex-start;
    flex: 0 1 auto;
    min-width: 0;
    height: 100%;
    border: none;
    background: transparent;
    color: inherit;
    font-size: var(--list-header-font-size);
    font-weight: 700;
    letter-spacing: 0.02em;
    text-transform: uppercase;
    cursor: pointer;
    padding: 0;
    text-align: left;
  }

  .header-controls.align-right {
    justify-content: flex-end;
  }

  .header-controls.align-right .header-btn {
    justify-content: flex-end;
    text-align: right;
  }

  .header-label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .header-btn.inert {
    cursor: default;
    pointer-events: none;
  }

  .header-btn.active-sort {
    color: var(--fg);
  }

  .header-btn:focus-visible {
    outline: var(--focus-ring-width) solid var(--focus-ring-color);
    outline-offset: var(--focus-ring-offset);
  }

  .sort-icon {
    flex: 0 0 auto;
    font-size: var(--list-header-sort-icon-size);
    opacity: 0.8;
    display: inline-flex;
    align-items: center;
    transition: transform 120ms ease;
  }

  .sort-icon.inactive {
    opacity: 0.35;
  }

  .sort-icon.desc {
    transform: rotate(180deg);
  }

  .filter-btn {
    width: calc(var(--list-header-sort-icon-size) + 6px);
    height: calc(var(--list-header-sort-icon-size) + 6px);
    border: none;
    background: transparent;
    color: inherit;
    cursor: pointer;
    padding: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
  }

  .filter-icon {
    width: calc(var(--list-header-sort-icon-size) + 4px);
    height: calc(var(--list-header-sort-icon-size) + 4px);
    fill: currentColor;
    opacity: 0.35;
  }

  .filter-btn.active .filter-icon {
    color: var(--filter-active, var(--accent-error-text));
    opacity: 1;
  }
</style>
