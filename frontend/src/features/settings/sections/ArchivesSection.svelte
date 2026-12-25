<script lang="ts">
  import Checkbox from '../../../shared/ui/Checkbox.svelte'
  import Slider from '../../../shared/ui/Slider.svelte'
  import { rarSupportNote, type Settings } from '../settingsTypes'

  export let show = false
  export let showArchiveNameRow = false
  export let showArchiveLevelRow = false
  export let showAfterExtractRow = false
  export let showRarNoteRow = false
  export let settings: Settings
  export let onPatch: (patch: Partial<Settings>) => void = () => {}
  export let onChangeArchiveName: (value: string) => void = () => {}
  export let onChangeArchiveLevel: (value: number) => void = () => {}
  export let onToggleOpenDestAfterExtract: (value: boolean) => void = () => {}
</script>

{#if show}
  <div class="group-divider" aria-hidden="true"></div>
  <div class="group-heading">Archives</div><div class="group-spacer"></div>

  {#if showArchiveNameRow}
    <label class="form-label" for="settings-archive-name">Default archive name</label>
    <div class="form-control archive-name">
      <input
        id="settings-archive-name"
        type="text"
        value={settings.archiveName}
        on:input={(e) => {
          const val = (e.currentTarget as HTMLInputElement).value
          onPatch({ archiveName: val })
          onChangeArchiveName(val)
        }}
      />
      <span class="suffix">.zip</span>
    </div>
  {/if}

  {#if showArchiveLevelRow}
    <label class="form-label" for="settings-archive-level">ZIP level</label>
    <div class="form-control">
      <Slider
        id="settings-archive-level"
        min="0"
        max="9"
        step="1"
        value={settings.archiveLevel}
        on:input={(e) => {
          const next = e.detail.value
          onPatch({ archiveLevel: next })
          onChangeArchiveLevel(next)
        }}
      />
      <small>Level {settings.archiveLevel}</small>
    </div>
  {/if}

  {#if showAfterExtractRow}
    <div class="form-label">After extract</div>
    <div class="form-control checkbox">
      <Checkbox
        checked={settings.openDestAfterExtract}
        on:change={(e) => {
          const next = (e.target as HTMLInputElement).checked
          onPatch({ openDestAfterExtract: next })
          onToggleOpenDestAfterExtract(next)
        }}
      >
        Open destination after extract
      </Checkbox>
    </div>
  {/if}

  {#if showRarNoteRow}
    <div class="form-label">Note</div>
    <div class="form-control">
      <p class="note">{rarSupportNote}</p>
    </div>
  {/if}
{/if}
