<script lang="ts">
  import ModalShell from '../../../shared/ui/ModalShell.svelte'
  import { autoSelectOnOpen } from '../../../shared/ui/modalUtils'
  import { visibleText } from '../../../shared/ui/visibleText'

  export let open = false
  export let entryName = ''
  export let value = ''
  export let error = ''
  export let onConfirm: (name: string) => void = () => {}
  export let onCancel: () => void = () => {}
  let inputEl: HTMLInputElement | null = null
  let selectedThisOpen = false

  $: autoSelectOnOpen({
    open,
    input: inputEl,
    selectedThisOpen,
    setSelected: (v: boolean) => (selectedThisOpen = v),
    strategy: 'basename',
    value,
  })
</script>

{#if open}
  <ModalShell
    open={open}
    modalWidth="360px"
    onClose={onCancel}
    initialFocusSelector="input"
    selectTextOnFocus={false}
    restoreFocusToAncestor={true}
  >
    <svelte:fragment slot="header">Rename</svelte:fragment>
    <p class="muted entry-name">{visibleText(entryName)}</p>
    {#if error}
      <div id="rename-entry-error" class="pill error" role="alert">{visibleText(error)}</div>
    {/if}
    <input
      id="rename-entry-name"
      autocomplete="off"
      aria-label="New name"
      aria-invalid={Boolean(error)}
      aria-describedby={error ? 'rename-entry-error' : undefined}
      bind:this={inputEl}
      bind:value={value}
      on:keydown={(e) => {
        if (e.key === 'Enter') {
          e.preventDefault()
          onConfirm(value)
        }
      }}
    />
    <div slot="actions">
      <button type="button" class="secondary" on:click={onCancel}>Cancel</button>
      <button type="button" on:click={() => onConfirm(value)}>Rename</button>
    </div>
  </ModalShell>
{/if}

<style>
  .entry-name { overflow-wrap: anywhere; }
</style>
