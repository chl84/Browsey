<script lang="ts">
  import { onDestroy } from 'svelte'
  import Checkbox from '../../../shared/ui/Checkbox.svelte'
  import Radio from '../../../shared/ui/Radio.svelte'
  import ModalShell from '../../../shared/ui/ModalShell.svelte'
  import { autoSelectOnOpen } from '../../../shared/ui/modalUtils'
  import { visibleText } from '../../../shared/ui/visibleText'
  import type { Entry } from '../model/types'
  import type {
    AdvancedRenamePayload,
    SequenceMode,
    SequencePlacement,
  } from '../modals/advancedRenameModal'

  export let open = false
  export let entries: Entry[] = []
  export let regex = ''
  export let replacement = ''
  export let prefix = ''
  export let suffix = ''
  export let caseSensitive = true
  export let keepExtension = true
  export let sequenceMode: SequenceMode = 'none'
  export let sequencePlacement: SequencePlacement = 'end'
  export let sequenceStart = 1
  export let sequenceStep = 1
  export let sequencePad = 2
  export let error = ''
  export let onChange: (payload: AdvancedRenamePayload) => void = () => {}
  export let onConfirm: () => void = () => {}
  export let onCancel: () => void = () => {}

  let regexInput: HTMLInputElement | null = null
  let leftStackEl: HTMLDivElement | null = null
  let selectedThisOpen = false
  let pairedPreviewPanelHeightPx: number | null = null
  let leftStackResizeObserver: ResizeObserver | null = null
  type PreviewRow = { original: string; next: string }
  export let preview: PreviewRow[] = []
  export let previewError = ''
  export let previewLoading = false
  $: visibleError = error || previewError

  // Every key press changes every name, and updating thousands of rows takes longer than
  // that. The rest are drawn when the user scrolls towards them.
  const PREVIEW_ROWS = 200
  let previewRows = PREVIEW_ROWS
  $: if (!open) previewRows = PREVIEW_ROWS
  const showMoreRows = (event: Event) => {
    const box = event.currentTarget as HTMLElement
    const below = box.scrollHeight - box.scrollTop - box.clientHeight
    if (previewRows < entries.length && below < box.clientHeight) previewRows += PREVIEW_ROWS
  }

  const handleChange = () => {
    onChange({
      regex,
      replacement,
      prefix,
      suffix,
      caseSensitive,
      keepExtension,
      sequenceMode,
      sequencePlacement,
      sequenceStart: Number(sequenceStart),
      sequenceStep: Number(sequenceStep),
      sequencePad: Number(sequencePad),
    })
  }

  $: autoSelectOnOpen({
    open,
    input: regexInput,
    selectedThisOpen,
    setSelected: (v: boolean) => (selectedThisOpen = v),
    value: regex,
  })

  let sequenceExample = '—'
  $: sequenceExample =
    sequenceMode === 'numeric' ? '001, 002, 003…' : sequenceMode === 'alpha' ? 'AA, AB, AC…' : '—'

  const updatePairedPreviewPanelHeight = () => {
    if (!open || !leftStackEl) {
      pairedPreviewPanelHeightPx = null
      return
    }
    pairedPreviewPanelHeightPx = Math.ceil(leftStackEl.getBoundingClientRect().height)
  }

  const bindLeftStackHeightObserver = (node: HTMLDivElement) => {
    leftStackResizeObserver?.disconnect()
    if (typeof ResizeObserver === 'undefined') {
      leftStackResizeObserver = null
      updatePairedPreviewPanelHeight()
      return
    }
    const observer = new ResizeObserver(() => {
      updatePairedPreviewPanelHeight()
    })
    observer.observe(node)
    leftStackResizeObserver = observer
    updatePairedPreviewPanelHeight()
  }

  $: if (open && leftStackEl) {
    bindLeftStackHeightObserver(leftStackEl)
  }

  $: if (!open) {
    pairedPreviewPanelHeightPx = null
    leftStackResizeObserver?.disconnect()
    leftStackResizeObserver = null
  }

  onDestroy(() => {
    leftStackResizeObserver?.disconnect()
    leftStackResizeObserver = null
  })
</script>

{#if open}
  <ModalShell
    open={open}
    onClose={onCancel}
    initialFocusSelector="input[name='regex']"
    guardOverlayPointer={true}
    modalClass="advanced-rename-modal"
    modalWidth="900px"
  >
    <svelte:fragment slot="header">Advanced Rename</svelte:fragment>

    <div class="content-scroll">
      {#if visibleError}
        <div class="pill error" role="alert">{visibleText(visibleError)}</div>
      {/if}

      <div class="layout-grid">
        <div class="left-stack" bind:this={leftStackEl}>
          <div class="panel">
            <div class="field">
              <label for="advanced-rename-regex">Match (regex optional)</label>
              <input
                id="advanced-rename-regex"
                name="regex"
                type="text"
                autocomplete="off"
                bind:this={regexInput}
                bind:value={regex}
                on:input={handleChange}
              />
              <div class="muted">Leave empty to apply replacement/prefix/suffix/sequence to full name.</div>
              <div class="checkbox-row">
                <Checkbox bind:checked={caseSensitive} on:change={handleChange}>Case sensitive</Checkbox>
                <Checkbox bind:checked={keepExtension} on:change={handleChange}>Keep extension</Checkbox>
              </div>
            </div>

            <label class="field">
              <span>Replacement</span>
              <input type="text" autocomplete="off" bind:value={replacement} on:input={handleChange} />
              <div class="muted">Use $1, $2 for capture groups if regex is set.</div>
            </label>

            <div class="field-row">
              <label class="field">
                <span>Prefix</span>
                <input type="text" autocomplete="off" bind:value={prefix} on:input={handleChange} />
              </label>

              <label class="field">
                <span>Suffix</span>
                <input type="text" autocomplete="off" bind:value={suffix} on:input={handleChange} />
              </label>
            </div>
          </div>

          <div class="panel">
            <fieldset class="field sequence">
              <legend>Sequence</legend>
              <Radio name="seq-mode" value="none" checked={sequenceMode === 'none'}
                on:change={() => { sequenceMode = 'none'; handleChange() }}>None</Radio>
              <Radio name="seq-mode" value="numeric" checked={sequenceMode === 'numeric'}
                on:change={() => { sequenceMode = 'numeric'; handleChange() }}>Numeric</Radio>
              <Radio name="seq-mode" value="alpha" checked={sequenceMode === 'alpha'}
                on:change={() => { sequenceMode = 'alpha'; handleChange() }}>Alphanumeric</Radio>
              <div class="field sequence-position">
                <span>Position</span>
                <div class="sequence-position-options">
                    <Radio
                      name="seq-placement"
                      value="start"
                      checked={sequencePlacement === 'start'}
                      on:change={() => { sequencePlacement = 'start'; handleChange() }}
                      disabled={sequenceMode === 'none'}
                    >Start</Radio>
                    <Radio
                      name="seq-placement"
                      value="end"
                      checked={sequencePlacement === 'end'}
                      on:change={() => { sequencePlacement = 'end'; handleChange() }}
                      disabled={sequenceMode === 'none'}
                    >End</Radio>
                </div>
              </div>
              <div class="sequence-grid">
                <label>
                  <span>Start</span>
                  <input type="number" bind:value={sequenceStart} on:input={handleChange} disabled={sequenceMode === 'none'} />
                </label>
                <label>
                  <span>Step</span>
                  <input type="number" bind:value={sequenceStep} on:input={handleChange} disabled={sequenceMode === 'none'} />
                </label>
                <label>
                  <span>Pad</span>
                  <input
                    type="number"
                    min="0"
                    max="8"
                    bind:value={sequencePad}
                    on:input={handleChange}
                    disabled={sequenceMode === 'none'}
                  />
                </label>
              </div>
              <div class="muted">Example: {sequenceExample}</div>
            </fieldset>
          </div>
        </div>

        <div
          class="panel preview preview-panel"
          style={pairedPreviewPanelHeightPx ? `--paired-preview-panel-height:${pairedPreviewPanelHeightPx}px` : undefined}
        >
          <span>Preview</span>
          <div class="preview-box" aria-busy={previewLoading} on:scroll={showMoreRows}>
            {#if entries.length === 0}
              <div class="muted">No items selected</div>
            {:else}
              <ul>
                {#each entries.slice(0, previewRows) as entry, idx}
                  <li>
                    <span class="old">{visibleText(entry.name)}</span>
                    <span class="arrow">→</span>
                    <span class="new">{visibleText(preview[idx]?.next ?? '(preview)')}</span>
                  </li>
                {/each}
                {#if entries.length > previewRows}
                  <li class="muted">{entries.length - previewRows} more…</li>
                {/if}
              </ul>
            {/if}
          </div>
        </div>
      </div>
    </div>

    <div slot="actions">
      <button type="button" class="secondary" on:click={onCancel}>Cancel</button>
      <button type="button" on:click={onConfirm} disabled={Boolean(visibleError) || entries.length === 0}>Apply</button>
    </div>
  </ModalShell>
{/if}

<style>
  :global(.modal.advanced-rename-modal) {
    overflow: hidden;
  }

  .content-scroll {
    display: flex;
    flex-direction: column;
    gap: var(--modal-gap);
    min-height: 0;
    flex: 1 1 auto;
    overflow: auto;
  }

  .layout-grid {
    display: flex;
    flex-wrap: wrap;
    gap: var(--modal-gap);
    margin-bottom: 0;
    min-height: 0;
  }

  .left-stack {
    display: flex;
    flex-direction: column;
    gap: var(--modal-gap);
    min-height: 0;
    flex: 1 1 240px;
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: var(--modal-field-gap);
  }

  .field-row {
    display: grid;
    grid-template-columns: repeat(2, minmax(65px, 1fr));
    gap: var(--modal-field-gap);
    margin-top: var(--modal-field-gap);
  }

  .checkbox-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: calc(var(--modal-field-gap) * 2);
  }

  .sequence {
    border: 1px solid var(--border);
    padding: var(--modal-input-padding-x);
    gap: var(--modal-field-gap);
  }

  .sequence-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(65px, 1fr));
    gap: var(--modal-field-gap);
  }

  .sequence-grid input {
    width: 100%;
    box-sizing: border-box;
  }

  .sequence-position-options {
    display: flex;
    flex-wrap: wrap;
    gap: var(--modal-field-gap);
  }

  .preview-box {
    border: 1px solid var(--border);
    padding: var(--modal-input-padding-x);
    border-radius: 0;
    background: var(--bg-raised);
    width: 100%;
    box-sizing: border-box;
    height: 50vh;
    max-height: 50vh;
    overflow: auto;
  }

  .preview-panel {
    display: flex;
    flex-direction: column;
    gap: var(--modal-field-gap);
    width: 100%;
    margin-top: var(--modal-gap);
    flex: 1 1 360px;
  }

  @media (min-width: 700px) {
    .layout-grid {
      flex-wrap: nowrap;
      align-items: flex-start;
    }
    .preview-panel {
      margin-top: 0;
      min-height: 0;
      height: var(--paired-preview-panel-height, auto);
      max-height: var(--paired-preview-panel-height, none);
    }
    .preview-box {
      height: auto;
      max-height: none;
      min-height: 0;
      flex: 1 1 auto;
    }
  }

  @media (max-width: 699px) and (max-height: 760px) {
    .preview-box {
      height: 30vh;
      max-height: 30vh;
    }
  }

  @media (max-width: 640px) {
    .field-row {
      grid-template-columns: 1fr;
    }
  }

  .preview ul {
    list-style: none;
    padding: 0;
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: var(--modal-field-gap);
  }

  .old {
    color: var(--fg-muted);
  }

  .new {
    color: var(--fg);
    font-weight: 600;
  }

  .arrow {
    margin: 0 var(--modal-field-gap);
    color: var(--fg-muted);
  }
</style>
