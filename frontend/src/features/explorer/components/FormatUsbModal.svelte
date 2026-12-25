<script lang="ts">
  import ModalShell from '@/shared/ui/ModalShell.svelte'
  import ProgressBar from '@/shared/ui/ProgressBar.svelte'
  import { visibleText } from '@/shared/ui/visibleText'
  import { isUnmountedUsb, usbVolumeLabelError, type UsbFilesystem, type UsbFormatInfo, type UsbFormatResult, type UsbFormatProgress } from '../services/drives.service'

  export let open = false
  export let volumeLabel = ''
  /** Where the chosen volume is mounted, or its usb-volume:// address when it is not. */
  export let volumePath = ''
  export let info: UsbFormatInfo | null = null
  export let filesystem: UsbFilesystem = 'exfat'
  export let label = ''
  export let result: UsbFormatResult | null = null
  export let busy = false
  export let progress: UsbFormatProgress | null = null
  export let error = ''
  export let onRetry: () => void = () => {}
  let copyStatus = ''
  $: if (!error || !open) copyStatus = ''
  const copyError = async () => {
    try {
      await navigator.clipboard.writeText(error)
      copyStatus = 'Error details copied.'
    } catch {
      copyStatus = 'Could not copy automatically. Select and copy the details above.'
    }
  }
  export let onConfirm: () => void = () => {}
  export let onCancel: () => void = () => {}
  export let onOpen: () => void = () => {}

  const formatBytes = (bytes: number) => {
    if (bytes <= 0) return 'Unknown size'
    const units = ['B', 'KB', 'MB', 'GB', 'TB']
    const index = Math.min(Math.floor(Math.log(bytes) / Math.log(1000)), units.length - 1)
    return `${(bytes / 1000 ** index).toFixed(index >= 3 ? 1 : 0)} ${units[index]}`
  }

  $: filesystems = info?.filesystems ?? []
  $: availableFilesystems = filesystems.filter((item) => item.available)
  $: unavailableFilesystems = filesystems.filter((item) => !item.available)
  $: selectedFilesystem = filesystems.find((item) => item.id === filesystem)
  $: labelError = usbVolumeLabelError(label, selectedFilesystem)
  $: canConfirm = !busy && Boolean(selectedFilesystem?.available) && !labelError
  $: mountedAt = !volumePath || isUnmountedUsb(volumePath) ? 'Not mounted' : volumePath
</script>

{#if open}
  <ModalShell
    open={open}
    modalWidth="420px"
    onClose={() => {
      if (!busy) onCancel()
    }}
    closeOnEscape={!busy}
    closeOnOverlay={!busy}
    initialFocusSelector="button[data-cancel='1']"
  >
    <svelte:fragment slot="header">{result ? 'USB drive ready' : 'Format USB drive?'}</svelte:fragment>

    {#if result}
      <p class="muted">
        {result.label || info?.model || volumeLabel} is formatted as {result.filesystem} and ready to use.
      </p>
      <dl class="details">
        <div><dt>Size</dt><dd>{formatBytes(result.sizeBytes)}</dd></div>
        {#if result.mountPath}<div><dt>Mounted at</dt><dd>{visibleText(result.mountPath)}</dd></div>{/if}
      </dl>
    {:else if info}
      <p>
        This permanently erases all data on {#if volumeLabel}“{visibleText(volumeLabel)}”{:else}this drive{/if}, replaces its partition layout, and uses the entire USB drive. Check that this is the right one:
      </p>
      <dl class="details">
        {#if volumeLabel}<div><dt>Label</dt><dd>{visibleText(volumeLabel)}</dd></div>{/if}
        <div><dt>Model</dt><dd>{visibleText(info.model)}</dd></div>
        <div><dt>Size</dt><dd>{formatBytes(info.sizeBytes)}</dd></div>
        <div><dt>Device</dt><dd>{info.device}</dd></div>
        <div><dt>Mounted at</dt><dd>{visibleText(mountedAt)}</dd></div>
      </dl>
      <label class="field" for="usb-volume-label">
        <span>Volume name <em>(optional)</em></span>
        <input id="usb-volume-label" bind:value={label} maxlength={selectedFilesystem?.labelMaxLength ?? 11} autocomplete="off" disabled={busy}
          aria-invalid={Boolean(labelError)} aria-describedby={labelError ? 'usb-label-error' : undefined} />
      </label>
      {#if labelError}<p id="usb-label-error" class="label-error" role="alert">{labelError}</p>{/if}
      <label class="field" for="usb-filesystem">
        <span>Filesystem</span>
        <select id="usb-filesystem" bind:value={filesystem} disabled={busy || availableFilesystems.length === 0}>
          {#each filesystems as option}
            <option value={option.id} disabled={!option.available}>{option.label} — {option.available ? option.description : 'unavailable'}</option>
          {/each}
        </select>
      </label>
      {#if unavailableFilesystems.length}
        <p class="muted tool-hint">
          Unavailable: {unavailableFilesystems.map((item) => `${item.label} requires ${item.requiredTool}`).join('; ')}.
          Install the matching filesystem utilities, then reopen this dialog.
        </p>
      {/if}
    {:else if !error}
      <p class="muted">Inspecting the USB drive…</p>
    {/if}

    {#if busy}
      <section class="format-progress" aria-label="Formatting status">
        <p role="status">{progress?.phase ?? 'Preparing USB drive'}</p>
        <ProgressBar percent={progress?.percent ?? null} label="Formatting progress" />
        {#if progress?.percent != null}
          <p class="muted">{Math.round(progress.percent)}% of current step</p>
        {/if}
        <p class="muted">Do not unplug the USB drive. Formatting may take several minutes.</p>
      </section>
    {/if}

    {#if error}
      <div class="format-error" role="alert"><pre>{error}</pre></div>
      <button type="button" class="secondary" on:click={copyError}>Copy error details</button>
      <p role="status">{copyStatus}</p>
      <p class="muted">Check the drive before trying again. If formatting succeeded but mounting failed, close this dialog and use “Mount and open” in Partitions.</p>
    {/if}

    <div slot="actions">
      {#if result}
        <button type="button" data-cancel="1" class="secondary" on:click={onCancel}>Done</button>
        {#if result.mountPath}<button type="button" on:click={onOpen}>Open USB</button>{/if}
      {:else}
        <button type="button" data-cancel="1" class="secondary" on:click={onCancel} disabled={busy}>Cancel</button>
        {#if error && !info}<button type="button" on:click={onRetry} disabled={busy}>Inspect again</button>{/if}
        <button type="button" class="danger" on:click={() => { if (canConfirm) onConfirm() }} disabled={!canConfirm}>
          {#if busy}
            Working...
          {:else}
            Format and erase
          {/if}
        </button>
      {/if}
    </div>
  </ModalShell>
{/if}

<style>
  .format-progress { display: grid; gap: 10px; }
  .label-error { color: var(--danger, var(--fg)); }
  .tool-hint { overflow-wrap: anywhere; }
  .format-progress p { margin: 0; }
  .format-error { max-height: 180px; overflow: auto; }
  pre { white-space: pre-wrap; overflow-wrap: anywhere; user-select: text; color: var(--danger, var(--fg)); }
  .details { margin: 0; display: grid; gap: 6px; }
  .details div { display: grid; grid-template-columns: 86px minmax(0, 1fr); gap: 8px; }
  dt { color: var(--fg-muted); }
  dd { margin: 0; overflow-wrap: anywhere; }
  em { color: var(--fg-muted); font-style: normal; font-weight: normal; }
</style>
