<script lang="ts">
  export let path = ''

  // The last folder says most about where an item is, so the ones above it give way first.
  $: split = Math.max(0, path.lastIndexOf('/'))
</script>

<span class="folder"><span class="ancestors">{path.slice(0, split)}</span><span class="last">{path.slice(split)}</span></span>

<style>
  .folder {
    display: flex;
    min-width: 0;
    color: var(--fg-muted);
    font-size: var(--font-size-small);
    white-space: pre;
  }

  .ancestors,
  .last {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .ancestors {
    flex-shrink: 1000;
  }
</style>
