<script lang="ts">
  import Checkbox from '../../../shared/ui/Checkbox.svelte'
  import Radio from '../../../shared/ui/Radio.svelte'
  import type { Settings } from '../settingsTypes'

  export let show = false
  export let showDefaultViewRow = false
  export let showFoldersFirstRow = false
  export let showShowHiddenRow = false
  export let showHiddenFilesLastRow = false
  export let showStartDirRow = false
  export let showConfirmDeleteRow = false
  export let hiddenFilesLastDisabled = false
  export let settings: Settings
  export let onPatch: (patch: Partial<Settings>) => void = () => {}
  export let onChangeDefaultView: (value: 'list' | 'grid') => void = () => {}
  export let onToggleFoldersFirst: (value: boolean) => void = () => {}
  export let onToggleShowHidden: (value: boolean) => void = () => {}
  export let onToggleHiddenFilesLast: (value: boolean) => void = () => {}
  export let onChangeStartDir: (value: string) => void = () => {}
  export let onToggleConfirmDelete: (value: boolean) => void = () => {}
</script>

{#if show}
  <div class="group-heading">General</div><div class="group-spacer"></div>

  {#if showDefaultViewRow}
    <div class="form-label" id="settings-default-view">Default view</div>
    <div class="form-control radios" role="radiogroup" aria-labelledby="settings-default-view">
      <Radio
        name="default-view"
        value="list"
        checked={settings.defaultView === 'list'}
        on:change={() => {
          onPatch({ defaultView: 'list' })
          onChangeDefaultView('list')
        }}
      >List</Radio>
      <Radio
        name="default-view"
        value="grid"
        checked={settings.defaultView === 'grid'}
        on:change={() => {
          onPatch({ defaultView: 'grid' })
          onChangeDefaultView('grid')
        }}
      >Grid</Radio>
    </div>
  {/if}

  {#if showFoldersFirstRow}
    <div class="form-label">Folders first</div>
    <div class="form-control checkbox">
      <Checkbox
        checked={settings.foldersFirst}
        on:change={(e) => {
          const next = (e.target as HTMLInputElement).checked
          onPatch({ foldersFirst: next })
          onToggleFoldersFirst(next)
        }}
      >
        Show folders before files
      </Checkbox>
    </div>
  {/if}

  {#if showShowHiddenRow}
    <div class="form-label">Show hidden</div>
    <div class="form-control checkbox">
      <Checkbox
        checked={settings.showHidden}
        on:change={(e) => {
          const next = (e.target as HTMLInputElement).checked
          onPatch({ showHidden: next })
          onToggleShowHidden(next)
        }}
      >
        Show hidden files by default
      </Checkbox>
    </div>
  {/if}

  {#if showHiddenFilesLastRow}
    <div class="form-label">Hidden files last</div>
    <div class="form-control checkbox">
      <Checkbox
        checked={settings.hiddenFilesLast}
        disabled={hiddenFilesLastDisabled}
        on:change={(e) => {
          const next = (e.target as HTMLInputElement).checked
          onPatch({ hiddenFilesLast: next })
          onToggleHiddenFilesLast(next)
        }}
      >
        Place hidden items at the end
        <svelte:fragment slot="description">
          {#if hiddenFilesLastDisabled}
            <small>Enable "Show hidden" to change this</small>
          {/if}
        </svelte:fragment>
      </Checkbox>
    </div>
  {/if}

  {#if showStartDirRow}
    <label class="form-label" for="settings-start-dir">Start directory</label>
    <div class="form-control">
      <input
        id="settings-start-dir"
        type="text"
        value={settings.startDir}
        placeholder="~ or /path"
        on:input={(e) => {
          const next = (e.currentTarget as HTMLInputElement).value
          onPatch({ startDir: next })
          onChangeStartDir(next)
        }}
      />
    </div>
  {/if}

  {#if showConfirmDeleteRow}
    <div class="form-label">Confirm delete</div>
    <div class="form-control checkbox">
      <Checkbox
        checked={settings.confirmDelete}
        on:change={(e) => {
          const next = (e.target as HTMLInputElement).checked
          onPatch({ confirmDelete: next })
          onToggleConfirmDelete(next)
        }}
      >
        Ask before permanent delete
      </Checkbox>
    </div>
  {/if}
{/if}
