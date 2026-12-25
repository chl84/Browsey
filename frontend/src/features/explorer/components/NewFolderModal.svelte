<script lang="ts">
  import ModalShell from '../../../shared/ui/ModalShell.svelte'
  import { autoSelectOnOpen } from '../../../shared/ui/modalUtils'
  import { visibleText } from '../../../shared/ui/visibleText'

  export let open = false
  export let value = ''
  export let error = ''
  export let hint = ''
  export let title = 'New folder'
  export let confirmLabel = 'Create'
  export let inputId = 'new-folder-name'
  export let onConfirm: (name: string) => void = () => {}
  export let onCancel: () => void = () => {}

  let inputEl: HTMLInputElement | null = null
  let selectedThisOpen = false

  $: autoSelectOnOpen({
    open,
    input: inputEl,
    selectedThisOpen,
    setSelected: (v: boolean) => (selectedThisOpen = v),
    value,
  })
</script>

{#if open}
  <ModalShell
    open={open}
    modalWidth="360px"
    onClose={onCancel}
    initialFocusSelector="input"
  >
    <svelte:fragment slot="header">{title}</svelte:fragment>

    {#if error}
      <div id={`${inputId}-error`} class="pill error" role="alert">{visibleText(error)}</div>
    {/if}

    <input
      id={inputId}
      autocomplete="off"
      aria-label={`${title} name`}
      aria-invalid={Boolean(error)}
      aria-describedby={error ? `${inputId}-error` : undefined}
      bind:this={inputEl}
      bind:value={value}
      on:keydown={(e) => {
        if (e.key === 'Enter') {
          e.preventDefault()
          onConfirm(value)
        }
      }}
    />
    {#if hint}
      <p class="muted">{hint}</p>
    {/if}

    <div slot="actions">
      <button type="button" class="secondary" on:click={onCancel}>Cancel</button>
      <button type="button" on:click={() => onConfirm(value)}>{confirmLabel}</button>
    </div>
  </ModalShell>
{/if}
