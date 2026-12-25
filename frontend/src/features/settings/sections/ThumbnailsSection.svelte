<script lang="ts">
  import Checkbox from '../../../shared/ui/Checkbox.svelte'
  import Slider from '../../../shared/ui/Slider.svelte'
  import type { Settings } from '../settingsTypes'

  export let show = false
  export let showVideoThumbsRow = false
  export let showCloudThumbsRow = false
  export let showFfmpegPathRow = false
  export let showThumbCacheRow = false
  export let thumbsDisabled = false
  export let settings: Settings
  export let onPatch: (patch: Partial<Settings>) => void = () => {}
  export let onToggleVideoThumbs: (value: boolean) => void = () => {}
  export let onToggleCloudThumbs: (value: boolean) => void = () => {}
  export let onChangeFfmpegPath: (value: string) => void = () => {}
  export let onChangeThumbCacheMb: (value: number) => void = () => {}
</script>

{#if show}
  <div class="group-divider" aria-hidden="true"></div>
  <div class="group-heading">Thumbnails</div><div class="group-spacer"></div>

  {#if showVideoThumbsRow}
    <div class="form-label">Video thumbs</div>
    <div class="form-control checkbox">
      <Checkbox
        checked={settings.videoThumbs}
        on:change={(e) => {
          const next = (e.target as HTMLInputElement).checked
          onPatch({ videoThumbs: next })
          onToggleVideoThumbs(next)
        }}
      >
        Enable video thumbnails (requires ffmpeg)
      </Checkbox>
    </div>
  {/if}

  {#if showCloudThumbsRow}
    <div class="form-label">Cloud thumbs</div>
    <div class="form-control checkbox">
      <Checkbox
        checked={settings.cloudThumbs}
        on:change={(e) => {
          const next = (e.target as HTMLInputElement).checked
          onPatch({ cloudThumbs: next })
          onToggleCloudThumbs(next)
        }}
      >
        Enable thumbnails for cloud images, PDF and SVG (network usage)
      </Checkbox>
    </div>
  {/if}

  {#if showFfmpegPathRow}
    <label class="form-label" for="settings-ffmpeg-path">FFmpeg path</label>
    <div class="form-control">
      <input
        id="settings-ffmpeg-path"
        type="text"
        value={settings.ffmpegPath}
        placeholder="auto-detect if empty"
        disabled={thumbsDisabled}
        on:input={(e) => {
          const next = (e.currentTarget as HTMLInputElement).value
          onPatch({ ffmpegPath: next })
          onChangeFfmpegPath(next)
        }}
      />
    </div>
  {/if}

  {#if showThumbCacheRow}
    <label class="form-label" for="settings-thumb-cache">Cache size</label>
    <div class="form-control">
      <Slider
        id="settings-thumb-cache"
        min="50"
        max="1000"
        step="50"
        value={settings.thumbCacheMb}
        disabled={thumbsDisabled}
        on:input={(e) => {
          const next = e.detail.value
          onPatch({ thumbCacheMb: next })
          onChangeThumbCacheMb(next)
        }}
      />
      <small>{settings.thumbCacheMb} MB</small>
    </div>
  {/if}
{/if}
