<script lang="ts">
  import ModalShell from '@/shared/ui/ModalShell.svelte'
  import Checkbox from '@/shared/ui/Checkbox.svelte'
  import TextField from '@/shared/ui/TextField.svelte'
  import { visibleText } from '@/shared/ui/visibleText'
  export let open = false
  export let path = ''
  export let error = ''
  export let onSubmit: (password: string) => void
  export let onCancel: () => void
  let password = ''
  let showPassword = false
  $: if (!open) { password = ''; showPassword = false }
  const submit = () => {
    const value = password
    password = ''
    onSubmit(value)
  }
</script>

{#if open}
  <ModalShell {open} onClose={onCancel} initialFocusSelector="#extract-password">
    <svelte:fragment slot="header">Archive password</svelte:fragment>
    <p class="archive-path">{visibleText(path)}</p>
    {#if error}<div class="pill error" role="alert">{visibleText(error)}</div>{/if}
    <form id="archive-password-form" on:submit|preventDefault={submit}>
      <label class="field">
        <span>Password</span>
        <TextField id="extract-password" type={showPassword ? 'text' : 'password'} bind:value={password}
          autocomplete="off" spellcheck={false} autocapitalize="none" />
      </label>
      <Checkbox bind:checked={showPassword}>Show password</Checkbox>
    </form>
    <div slot="actions">
      <button type="button" class="secondary" on:click={onCancel}>Cancel extraction</button>
      <button type="submit" form="archive-password-form">Extract</button>
    </div>
  </ModalShell>
{/if}

<style>
  .archive-path { overflow-wrap: anywhere; user-select: text; }
</style>
