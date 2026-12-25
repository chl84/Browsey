<script lang="ts">
  import { onMount } from 'svelte'
  import { listen, type UnlistenFn } from '@tauri-apps/api/event'
  import { getErrorMessage } from '@/shared/lib/error'
  import ConfirmActionModal from '@/shared/ui/ConfirmActionModal.svelte'
  import { confirmClose } from '../services/windowControls.service'

  /** Stops work that this page drives item by item, before the backend cancels its part. */
  export let onCancelWork: () => void = () => {}

  let open = false
  let closing = false
  let operations: string[] = []
  let error = ''

  export const ask = (running: string[]) => {
    if (closing) return
    operations = [...new Set(running)]
    error = ''
    open = true
  }

  $: message = [
    operations.length > 0 ? `Still running: ${operations.join(', ')}.` : 'Browsey is still working.',
    'Closing now cancels the work before it is finished.',
    error,
  ].filter(Boolean).join(' ')

  const cancelAndClose = async () => {
    closing = true
    error = ''
    try {
      onCancelWork()
      await confirmClose()
      open = false
    } catch (err) {
      error = `Could not close: ${getErrorMessage(err)}`
    } finally {
      closing = false
    }
  }

  // The window manager can ask to close as well; the backend then holds it back.
  onMount(() => {
    let disposed = false
    let unlisten: UnlistenFn | null = null
    void listen<{ operations?: string[] }>('close-blocked', (event) => ask(event.payload?.operations ?? []))
      .then((off) => {
        if (disposed) void off()
        else unlisten = off
      })
      .catch((err) => console.error('Failed to listen for blocked close requests', err))
    return () => {
      disposed = true
      void unlisten?.()
    }
  })
</script>

<ConfirmActionModal
  {open}
  busy={closing}
  title="Close Browsey while it is working?"
  {message}
  confirmLabel="Cancel work and close"
  cancelLabel="Keep working"
  danger
  onConfirm={() => void cancelAndClose()}
  onCancel={() => { open = false }}
/>
