<script lang="ts">
  import { visibleText } from './visibleText'

  export let message: string | null = null
</script>

{#if message}
  <div class="toast" role="status" aria-live="polite">
    <span class="text">{visibleText(message, { keepLineBreaks: true })}</span>
  </div>
{/if}

<style>
  .toast {
    pointer-events: none;
    position: fixed;
    bottom: 20px;
    right: 20px;
    background: var(--bg-raised);
    color: var(--fg);
    padding: 10px 14px;
    border-radius: 0;
    border: 1px solid var(--border);
    box-shadow: var(--shadow-lg);
    z-index: 30;
    max-width: 300px;
    font-size: 13px;
    display: inline-block;
    white-space: pre-wrap;
    word-break: break-word;
  }

  .text {
    display: inline;
  }
</style>
