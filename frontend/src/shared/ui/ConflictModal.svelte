<script lang="ts">
  import ModalShell from './ModalShell.svelte'
  import { visibleText } from './visibleText'

  export let open = false
  export let conflicts: { src: string; target: string; is_dir: boolean; repeated?: boolean }[] = []
  export let onSkip: () => void = () => {}
  export let onOverwrite: () => void = () => {}
  export let onRenameAll: () => void = () => {}
  export let onCancel: () => void = () => {}

  $: repeated = conflicts.filter((conflict) => conflict.repeated).length
  $: existing = conflicts.length - repeated
  $: hasFolder = conflicts.some((conflict) => conflict.is_dir && !conflict.repeated)
</script>

{#if open}
  <ModalShell
    open={open}
    onClose={onCancel}
    overlayClass="conflict-overlay"
    modalClass="conflict-modal"
    initialFocusSelector="button[data-default-action='1']"
  >
    <svelte:fragment slot="header">Items already exist</svelte:fragment>
    {#if existing > 0}
      <p>{existing} {existing === 1 ? 'item is' : 'items are'} already present in the destination.</p>
    {/if}
    {#if repeated > 0}
      <p>{repeated} {repeated === 1 ? 'item has' : 'items have'} the same name as another item you are pasting. Auto-rename and Overwrite keep them all.</p>
    {/if}
    {#if existing > 0}
      <p class="muted">
        {hasFolder
          ? 'Overwrite merges folders and replaces files with the same name inside them. Other existing files are replaced.'
          : 'Overwrite replaces the existing files.'}
      </p>
    {/if}
    <div class="conflicts">
      {#each conflicts as conflict, idx (`${conflict.src}\0${conflict.target}\0${idx}`)}
        <div class="row">
          <div class="name">
            {visibleText(conflict.src)}
          </div>
          <div class="target"><strong>→</strong> {visibleText(conflict.target)}{conflict.is_dir ? ' (folder)' : ''}</div>
        </div>
      {/each}
    </div>
    <div slot="actions">
      <button class="secondary" type="button" on:click={onCancel}>Cancel</button>
      <button class="secondary" type="button" on:click={onSkip}>Skip</button>
      <button class="secondary" type="button" data-default-action="1" on:click={onRenameAll}>Auto-rename</button>
      <button class="danger" type="button" on:click={onOverwrite}>Overwrite</button>
    </div>
  </ModalShell>
{/if}

<style>
  /* Styling is inherited from global modal rules in app.css */
  .conflicts {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
  }

  .row {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    padding: 0.5rem 0.75rem;
    border: 1px solid var(--border-subtle);
    background: var(--panel);
  }

  .name,
  .target {
    overflow-wrap: anywhere;
    line-height: 1.3;
  }

  .target strong {
    font-weight: 700;
  }
</style>
