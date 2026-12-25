<script context="module" lang="ts">
  let nextDialogId = 0
</script>

<script lang="ts">
  import { onDestroy, tick } from 'svelte'
  import { modalOpenState } from './modalOpenState'
  import { applyContainedWheelScrollAssist } from '../lib/wheelScrollAssist'
  import { blurTextEntryTargetOnEscape } from '../lib/escapeBlur'

  export let open = false
  export let title: string | null = null
  export let accessibleName: string | null = null
  export let onClose: () => void = () => {}
  export let closeOnEscape = true
  export let closeOnOverlay = true
  export let guardOverlayPointer = true
  export let overlayClass = ''
  export let modalClass = ''
  export let modalWidth: string | null = null
  export let initialFocusSelector: string | null = null
  export let selectTextOnFocus = true
  export let restoreFocusToAncestor = false

  let overlayPointerDown = false
  const titleId = `browsey-dialog-title-${++nextDialogId}`
  const dialog = Symbol('dialog')
  let overlayEl: HTMLDivElement | null = null
  let modalEl: HTMLDivElement | null = null
  let countedAsOpen = false
  let restoreFocusTarget: HTMLElement | null = null
  let restoreFocusFallback: HTMLElement | null = null
  let destroyed = false

  const placeOverlay = (node: HTMLElement) => {
    const parentDialog = node.parentElement?.closest('[role="dialog"]')
    const parentOverlay = parentDialog?.closest<HTMLElement>('.overlay, .modal-overlay')
    if (!parentOverlay) return
    // A nested dialog must be a sibling of its parent's scroll surface.
    // Native scrollbar layers can otherwise paint over fixed descendants.
    parentOverlay.appendChild(node)
    return { destroy: () => { node.remove() } }
  }

  const focusableSelectors = [
    'a[href]',
    'button:not([disabled])',
    'textarea:not([disabled])',
    'input:not([disabled]):not([type="hidden"])',
    'select:not([disabled])',
    '[tabindex]:not([tabindex="-1"])',
  ].join(', ')

  const getFocusableElements = () => {
    if (!modalEl) return []
    return Array.from(modalEl.querySelectorAll<HTMLElement>(focusableSelectors)).filter(
      (element) =>
        !element.hasAttribute('disabled') &&
        element.getAttribute('aria-hidden') !== 'true' &&
        element.getClientRects().length > 0,
    )
  }

  const trapTabFocus = (event: KeyboardEvent) => {
    const focusable = getFocusableElements()
    if (focusable.length === 0) {
      event.preventDefault()
      modalEl?.focus()
      return
    }
    const first = focusable[0]
    const last = focusable[focusable.length - 1]
    const active =
      typeof document !== 'undefined' && document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null
    const activeInside = active ? modalEl?.contains(active) : false

    if (event.shiftKey) {
      if (!activeInside || active === first) {
        event.preventDefault()
        last.focus()
      }
      return
    }
    if (!activeInside || active === last) {
      event.preventDefault()
      first.focus()
    }
  }

  const captureRestoreFocusTarget = () => {
    if (typeof document === 'undefined') return
    const active = document.activeElement
    restoreFocusTarget = active instanceof HTMLElement ? active : null
    restoreFocusFallback = restoreFocusTarget?.parentElement?.closest<HTMLElement>('[tabindex="0"]') ?? null
  }

  const restoreFocusAfterClose = () => {
    const target = restoreFocusTarget
    const fallback = restoreFocusFallback
    restoreFocusTarget = null
    restoreFocusFallback = null
    if (!target && !fallback) return
    void tick().then(() => {
      if (!destroyed && open) return
      const restore = restoreFocusToAncestor && fallback?.isConnected
        ? fallback : target?.isConnected ? target : fallback?.isConnected ? fallback : null
      if (!restore) return
      const active = typeof document !== 'undefined' ? document.activeElement : null
      if (active instanceof HTMLElement && active.isConnected && active !== document.body) {
        return
      }
      restore.focus()
    })
  }

  $: {
    if (open && !countedAsOpen) {
      captureRestoreFocusTarget()
      modalOpenState.enter(dialog)
      countedAsOpen = true
    } else if (!open && countedAsOpen) {
      modalOpenState.leave(dialog)
      countedAsOpen = false
      restoreFocusAfterClose()
    }
  }

  onDestroy(() => {
    destroyed = true
    if (!countedAsOpen) return
    modalOpenState.leave(dialog)
    countedAsOpen = false
    restoreFocusAfterClose()
  })

  $: if (open) {
    void tick().then(() => {
      if (!open || !modalEl) return
      const focusTarget = initialFocusSelector
        ? modalEl.querySelector<HTMLElement>(initialFocusSelector) ?? modalEl
        : modalEl
      focusTarget.focus()
      if (
        selectTextOnFocus &&
        (focusTarget instanceof HTMLInputElement || focusTarget instanceof HTMLTextAreaElement)
      ) {
        focusTarget.select()
      }
    })
  }

  const handleOverlayPointerDown = (e: PointerEvent) => {
    if (!guardOverlayPointer) return
    overlayPointerDown = e.target === e.currentTarget
  }

  const handleOverlayClick = (e: MouseEvent) => {
    if (!closeOnOverlay) return
    if (!guardOverlayPointer || (overlayPointerDown && e.target === e.currentTarget)) {
      onClose()
    }
    overlayPointerDown = false
  }

  const handleKeydown = (e: KeyboardEvent) => {
    if (e.key === 'Tab') {
      e.stopPropagation()
      trapTabFocus(e)
      return
    }
    if (blurTextEntryTargetOnEscape(e)) return
    if (e.key !== 'Escape') return
    // Escape ends here even when this dialog has to stay, so that no dialog below it closes instead.
    e.preventDefault()
    e.stopPropagation()
    if (closeOnEscape) onClose()
  }

  // Focus falls back to the page when the focused control is disabled or removed. These keys still
  // belong to the dialog on top.
  const handleStrayKeydown = (e: KeyboardEvent) => {
    if (e.key !== 'Escape' && e.key !== 'Tab') return
    if (!open || e.defaultPrevented || !modalOpenState.isTopmost(dialog)) return
    if (e.target instanceof Node && overlayEl?.contains(e.target)) return
    handleKeydown(e)
  }

  const handleWheel = (event: WheelEvent) => {
    if (!modalEl) return
    applyContainedWheelScrollAssist(modalEl, event)
  }

  const handleOverlayWheel = (event: WheelEvent) => {
    // The backdrop belongs to this dialog too; do not scroll one underneath.
    if (!event.ctrlKey && event.cancelable) event.preventDefault()
  }
</script>

<svelte:window on:keydown={handleStrayKeydown} />

{#if open}
  <div
    bind:this={overlayEl}
    use:placeOverlay
    class={`overlay ${overlayClass}`.trim()}
    role="presentation"
    tabindex="-1"
    on:pointerdown={handleOverlayPointerDown}
    on:click={handleOverlayClick}
    on:keydown={handleKeydown}
    on:wheel|stopPropagation={handleOverlayWheel}
  >
    <div
      class={`modal ${modalClass}`.trim()}
      role="dialog"
      aria-modal="true"
      aria-labelledby={accessibleName ? undefined : title || $$slots.header ? titleId : undefined}
      aria-label={accessibleName ?? (title || $$slots.header ? undefined : 'Dialog')}
      tabindex="0"
      style={modalWidth ? `--modal-width: ${modalWidth};` : undefined}
      on:click|stopPropagation
      on:keydown={handleKeydown}
      on:wheel|stopPropagation={handleWheel}
      bind:this={modalEl}
    >
      {#if title || $$slots.header}
        <header id={titleId}>
          {#if $$slots.header}
            <slot name="header" />
          {:else}
            {title}
          {/if}
        </header>
      {/if}
      <slot />
      {#if $$slots.actions}
        <div class="actions">
          <slot name="actions" />
        </div>
      {/if}
    </div>
  </div>
{/if}
