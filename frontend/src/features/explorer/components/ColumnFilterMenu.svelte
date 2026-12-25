<script lang="ts">
  import { onMount, onDestroy, tick } from 'svelte'
  import Checkbox from '../../../shared/ui/Checkbox.svelte'
  import { modalOpenState } from '../../../shared/ui/modalOpenState'
  import { visibleText } from '../../../shared/ui/visibleText'
  import type { FilterOption } from '../model/types'
  import { fullNameTooltip } from '../helpers/fullNameTooltip'

  export let open = false
  export let label = 'Filter'
  export let loading = false
  export let options: FilterOption[] = []
  export let selected: Set<string> = new Set()
  export let anchor: DOMRect | null = null

  export let onToggle: (id: string, checked: boolean) => void = () => {}
  export let onClose: () => void = () => {}

  const EDGE_MARGIN = 8
  // While open, the popup owns the keyboard: shortcuts must not reach the files behind it.
  const popup = Symbol('column filter')
  let cardEl: HTMLDivElement | null = null
  let restoreTarget: HTMLElement | null = null
  let wasOpen = false
  let left = 0
  let top = 0
  let maxHeight = 0

  const fields = () => Array.from(cardEl?.querySelectorAll<HTMLInputElement>('input') ?? [])
  const focusInside = () => cardEl?.contains(document.activeElement) ?? false

  const place = () => {
    if (!cardEl || !anchor) return
    top = Math.min(anchor.bottom + 4, Math.max(EDGE_MARGIN, window.innerHeight - 120))
    left = Math.max(EDGE_MARGIN, Math.min(anchor.left, window.innerWidth - cardEl.offsetWidth - EDGE_MARGIN))
    maxHeight = window.innerHeight - top - EDGE_MARGIN
  }

  const enter = () => {
    modalOpenState.enter(popup)
    restoreTarget = document.activeElement instanceof HTMLElement ? document.activeElement : null
  }

  const leave = () => {
    modalOpenState.leave(popup)
    const target = restoreTarget
    const returnFocus = focusInside()
    restoreTarget = null
    void tick().then(() => {
      if (target?.isConnected && (returnFocus || document.activeElement === document.body)) target.focus()
    })
  }

  $: if (open !== wasOpen) {
    wasOpen = open
    if (open) enter()
    else leave()
  }

  // The choices can arrive after the popup; until then the popup itself holds the focus.
  $: if (open && anchor) {
    void options
    void loading
    void tick().then(() => {
      if (!open || !cardEl) return
      place()
      if (!focusInside() || document.activeElement === cardEl) (fields()[0] ?? cardEl).focus()
    })
  }

  const handleCardKeydown = (event: KeyboardEvent) => {
    event.stopPropagation()
    const list = fields()
    const index = list.indexOf(document.activeElement as HTMLInputElement)
    let next: number | null = null
    if (event.key === 'ArrowDown' || (event.key === 'Tab' && !event.shiftKey)) next = (index + 1) % list.length
    if (event.key === 'ArrowUp' || (event.key === 'Tab' && event.shiftKey)) next = (Math.max(index, 0) - 1 + list.length) % list.length
    if (next === null) return
    event.preventDefault()
    list[next]?.focus()
  }

  const handleWindowKeydown = (event: KeyboardEvent) => {
    if (!open) return
    if (event.key === 'Escape') {
      event.preventDefault()
      onClose()
    }
  }

  onMount(() => {
    window.addEventListener('keydown', handleWindowKeydown, true);
  })

  onDestroy(() => {
    window.removeEventListener('keydown', handleWindowKeydown, true);
    if (wasOpen) leave()
  })

  const handleBackgroundClick = () => onClose()
  const handleBackgroundKeydown = (event: KeyboardEvent) => {
    if (event.key === 'Escape') {
      event.preventDefault()
      onClose()
    }
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault()
      onClose()
    }
  }
</script>

<svelte:window on:resize={place} />

{#if open && anchor}
  <div
    class="filter-layer"
    role="presentation"
    tabindex="-1"
    on:click={handleBackgroundClick}
    on:keydown={handleBackgroundKeydown}
  >
    <div
      class="filter-card"
      style={`top:${top}px;left:${left}px;max-height:${maxHeight}px;`}
      role="dialog"
      aria-modal="true"
      aria-label={label}
      aria-busy={loading}
      tabindex="-1"
      bind:this={cardEl}
      on:click|stopPropagation
      on:keydown={handleCardKeydown}
    >
      <div class="options">
        {#if loading}
          <div class="empty">Loading filters...</div>
        {:else if options.length === 0}
          <div class="empty">No filters available</div>
        {:else}
          {#each options as opt (opt.id)}
            <Checkbox
              className="option"
              checked={selected.has(opt.id)}
              on:change={(e) => onToggle(opt.id, (e.target as HTMLInputElement).checked)}
            >
              <span class="text" use:fullNameTooltip={() => opt.label}>{visibleText(opt.label)}</span>
              <svelte:fragment slot="description">
                {#if opt.description}
                  <span class="muted">{opt.description}</span>
                {/if}
              </svelte:fragment>
            </Checkbox>
          {/each}
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .filter-layer {
    position: fixed;
    inset: 0;
    z-index: 12;
    background: transparent;
  }

  .filter-card {
    position: absolute;
    display: flex;
    flex-direction: column;
    min-width: 200px;
    max-width: 260px;
    background: var(--bg);
    color: var(--fg);
    border: 1px solid var(--border);
    box-shadow: 0 6px 18px rgba(0, 0, 0, 0.18);
    border-radius: 0;
    padding: 8px 10px 10px;
  }

  .filter-card:focus {
    outline: none;
  }

  .options {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-height: 0;
    max-height: 260px;
    overflow-y: auto;
  }

  :global(.checkbox-field.option) {
    display: grid;
    grid-template-columns: auto 1fr;
    align-items: center;
    gap: 6px;
    font-size: 13px;
    line-height: 1.4;
    width: 100%;
  }

  .text {
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .muted {
    font-size: 12px;
    color: var(--fg-muted);
  }

  .empty {
    font-size: 12px;
    color: var(--fg-muted);
    padding: 2px 0;
  }
</style>
