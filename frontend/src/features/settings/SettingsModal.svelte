<script lang="ts">
  import ModalShell from '../../shared/ui/ModalShell.svelte'
  import ConfirmActionModal from '../../shared/ui/ConfirmActionModal.svelte'
  import TextField from '../../shared/ui/TextField.svelte'
  import { getErrorMessage } from '@/shared/lib/error'
  import { onMount } from 'svelte'
  import {
    loadCloudSetupStatus,
    probeCloudRemote,
    type CloudRemoteProbeStatus,
    type CloudSetupStatus,
  } from '@/features/network'
  import type { DefaultSortField, Density } from '@/features/explorer'
  import type { ShortcutBinding, ShortcutCommandId } from '@/features/shortcuts'
  import {
    createDebouncedAsyncRunner,
  } from './cloudSetup'
  import { DEFAULT_SETTINGS, restoreDefaultsCopy, type Settings } from './settingsTypes'
  import { createSettingsModalViewModel } from './hooks/useSettingsModalViewModel'
  import GeneralSection from './sections/GeneralSection.svelte'
  import SortingSection from './sections/SortingSection.svelte'
  import AppearanceSection from './sections/AppearanceSection.svelte'
  import ArchivesSection from './sections/ArchivesSection.svelte'
  import ThumbnailsSection from './sections/ThumbnailsSection.svelte'
  import ShortcutsSection from './sections/ShortcutsSection.svelte'
  import PerformanceSection from './sections/PerformanceSection.svelte'
  import InteractionSection from './sections/InteractionSection.svelte'
  import DataSection from './sections/DataSection.svelte'
  import AccessibilitySection from './sections/AccessibilitySection.svelte'
  import CloudSection from './sections/CloudSection.svelte'
  import AdvancedSection from './sections/AdvancedSection.svelte'
  import './SettingsModal.css'

  import type { ActivityApi } from '../explorer/hooks/createActivity'

  export let open = false
  export let onClose: () => void
  export let initialFilter = ''
  export let defaultViewValue: 'list' | 'grid' = 'list'
  export let showHiddenValue = true
  export let hiddenFilesLastValue = false
  export let foldersFirstValue = true
  export let confirmDeleteValue = true
  export let densityValue: Density = 'cozy'
  export let themeModeValue: Settings['themeMode'] = 'dark'
  export let systemThemeNameValue: string | null = null
  export let highContrastValue = false
  export let archiveNameValue = 'Archive'
  export let archiveLevelValue = 6
  export let openDestAfterExtractValue = true
  export let videoThumbsValue = true
  export let cloudThumbsValue = false
  export let cloudEnabledValue = false
  export let hardwareAccelerationValue = false
  export let ffmpegPathValue = ''
  export let thumbCacheMbValue = 300
  export let mountsPollMsValue = 8000
  export let doubleClickMsValue = 300
  export let logLevelValue: Settings['logLevel'] = 'warn'
  export let scrollbarWidthValue = 10
  export let rclonePathValue = ''
  export let sortFieldValue: DefaultSortField = 'name'
  export let sortDirectionValue: 'asc' | 'desc' = 'asc'
  export let startDirValue = '~'
  export let shortcuts: ShortcutBinding[] = []
  export let onChangeDefaultView: (value: 'list' | 'grid') => void = () => {}
  export let onToggleShowHidden: (value: boolean) => void = () => {}
  export let onToggleHiddenFilesLast: (value: boolean) => void = () => {}
  export let onToggleHighContrast: (value: boolean) => void = () => {}
  export let onToggleFoldersFirst: (value: boolean) => void = () => {}
  export let onToggleConfirmDelete: (value: boolean) => void = () => {}
  export let onChangeSortField: (value: typeof sortFieldValue) => void = () => {}
  export let onChangeSortDirection: (value: typeof sortDirectionValue) => void = () => {}
  export let onChangeStartDir: (value: string) => void = () => {}
  export let onChangeDensity: (value: Density) => void = () => {}
  export let onChangeThemeMode: (value: Settings['themeMode']) => void = () => {}
  export let onChangeArchiveName: (value: string) => void = () => {}
  export let onChangeArchiveLevel: (value: number) => void = () => {}
  export let onToggleOpenDestAfterExtract: (value: boolean) => void = () => {}
  export let onToggleVideoThumbs: (value: boolean) => void = () => {}
  export let onToggleCloudThumbs: (value: boolean) => void = () => {}
  export let onToggleCloudEnabled: (value: boolean) => Promise<void> | void = () => {}
  export let onToggleHardwareAcceleration: (value: boolean) => void = () => {}
  export let onChangeFfmpegPath: (value: string) => void = () => {}
  export let onChangeThumbCacheMb: (value: number) => void = () => {}
  export let onChangeMountsPollMs: (value: number) => void = () => {}
  export let onChangeDoubleClickMs: (value: number) => void = () => {}
  export let onChangeLogLevel: (value: Settings['logLevel']) => void = () => {}
  export let onChangeScrollbarWidth: (value: number) => void = () => {}
  export let onChangeRclonePath: (value: string) => Promise<void> | void = () => {}
  export let onRestoreDefaults: () => Promise<void> | void = () => {}
  export let onClearThumbCache: () => Promise<void> | void = () => {}
  export let onClearCloudOpenCache: () => Promise<void> | void = () => {}
  export let onClearStars: () => Promise<void> | void = () => {}
  export let onClearBookmarks: () => Promise<void> | void = () => {}
  export let onClearRecents: () => Promise<void> | void = () => {}
  export let onChangeShortcut: (
    commandId: ShortcutCommandId,
    accelerator: string,
  ) => Promise<void> | void = () => {}
  export let activityApi: ActivityApi | null = null

  let settings: Settings = { ...DEFAULT_SETTINGS }
  let cloudSetupStatus: CloudSetupStatus | null = null
  let cloudSetupStatusBusy = false
  let cloudSetupStatusError = ''
  let selectedProbeRemoteId = ''
  let cloudProbeStatus: CloudRemoteProbeStatus | null = null
  let cloudProbeBusy = false
  let cloudProbeError = ''
  let lastCloudSetupRequestId = 0
  let lastAppliedCloudEnabledValue = DEFAULT_SETTINGS.cloudEnabled
  let lastAppliedRclonePathValue = DEFAULT_SETTINGS.rclonePath
  let wasOpen = false
  let destroyed = false

  const patchSettings = (patch: Partial<Settings>) => {
    settings = { ...settings, ...patch }
  }

  const refreshCloudSetupStatus = async () => {
    if (!settings.cloudEnabled) {
      cloudSetupStatusBusy = false
      cloudSetupStatusError = ''
      cloudProbeStatus = null
      cloudProbeError = ''
      selectedProbeRemoteId = ''
      return
    }
    const requestId = ++lastCloudSetupRequestId
    cloudSetupStatusBusy = true
    try {
      const next = await loadCloudSetupStatus()
      if (requestId !== lastCloudSetupRequestId) return
      cloudSetupStatus = next
      cloudSetupStatusError = ''
    } catch (err) {
      if (requestId !== lastCloudSetupRequestId) return
      cloudSetupStatusError = getErrorMessage(err)
    } finally {
      if (requestId === lastCloudSetupRequestId) {
        cloudSetupStatusBusy = false
      }
    }
  }

  const rclonePathBlurRefresh = createDebouncedAsyncRunner(async (value: string) => {
    await onChangeRclonePath(value)
    lastAppliedRclonePathValue = value
    if (open && !destroyed) void refreshCloudSetupStatus()
  })

  const handleRclonePathBlur = (value: string) => {
    rclonePathBlurRefresh.schedule(value)
  }

  const handleCloudEnabledChange = async (value: boolean) => {
    if (!value) await rclonePathBlurRefresh.flush()
    await onToggleCloudEnabled(value)
    lastAppliedCloudEnabledValue = value
    if (!value) {
      cloudSetupStatusBusy = false
      cloudSetupStatusError = ''
      cloudProbeBusy = false
      cloudProbeStatus = null
      cloudProbeError = ''
      selectedProbeRemoteId = ''
      return
    }
    await refreshCloudSetupStatus()
  }

  const cloudProbeProgressEventName = () =>
    `cloud-probe-${Date.now()}-${Math.random().toString(16).slice(2)}`

  const handleRunCloudProbe = async () => {
    if (!settings.cloudEnabled || !selectedProbeRemoteId || cloudProbeBusy) {
      return
    }
    const progressEvent = cloudProbeProgressEventName()
    cloudProbeBusy = true
    cloudProbeError = ''
    try {
      await activityApi?.start(
        'Testing cloud connection…',
        progressEvent,
        () => activityApi?.requestCancel(progressEvent),
      )
      const next = await probeCloudRemote(selectedProbeRemoteId, progressEvent)
      cloudProbeStatus = next
      const cancelled =
        next.rc.state === 'cancelled' || next.cli.state === 'cancelled'
      if (cancelled) {
        activityApi?.clearNow(progressEvent)
        await activityApi?.cleanup(false, progressEvent)
      } else {
        activityApi?.hideSoon(progressEvent)
        await activityApi?.cleanup(true, progressEvent)
      }
    } catch (err) {
      cloudProbeError = getErrorMessage(err)
      activityApi?.clearNow(progressEvent)
      await activityApi?.cleanup(false, progressEvent)
    } finally {
      cloudProbeBusy = false
    }
  }

  const {
    filter,
    needle,
    setShortcuts,
    syncModalState,
    clearTarget,
    clearBusy,
    clearDialog,
    clearDialogMessage,
    requestClear,
    cancelClear,
    confirmClear,
    restoreDefaultsOpen,
    restoreDefaultsBusy,
    restoreDefaultsDialogMessage,
    requestRestoreDefaults,
    cancelRestoreDefaults,
    confirmRestoreDefaults,
    shortcutCaptureId,
    shortcutCaptureBusy,
    shortcutCaptureError,
    beginShortcutCapture,
    cancelShortcutCapture,
    handleWindowKeydown,
    buildFilterModel,
  } = createSettingsModalViewModel({
    onClose: () => onClose(),
    onChangeShortcut: (commandId, accelerator) => onChangeShortcut(commandId, accelerator),
    onRestoreDefaults: () => onRestoreDefaults(),
    onClearThumbCache: () => onClearThumbCache(),
    onClearCloudOpenCache: () => onClearCloudOpenCache(),
    onClearStars: () => onClearStars(),
    onClearBookmarks: () => onClearBookmarks(),
    onClearRecents: () => onClearRecents(),
  })

  let filterModel = buildFilterModel(settings)

  $: syncModalState(open, initialFilter)
  $: setShortcuts(shortcuts)
  $: if (settings.defaultView !== defaultViewValue) {
    patchSettings({ defaultView: defaultViewValue })
  }
  $: if (settings.showHidden !== showHiddenValue) {
    patchSettings({ showHidden: showHiddenValue })
  }
  $: if (settings.hiddenFilesLast !== hiddenFilesLastValue) {
    patchSettings({ hiddenFilesLast: hiddenFilesLastValue })
  }
  $: if (settings.foldersFirst !== foldersFirstValue) {
    patchSettings({ foldersFirst: foldersFirstValue })
  }
  $: if (settings.startDir !== startDirValue) {
    patchSettings({ startDir: startDirValue })
  }
  $: if (settings.confirmDelete !== confirmDeleteValue) {
    patchSettings({ confirmDelete: confirmDeleteValue })
  }
  $: if (settings.sortField !== sortFieldValue) {
    patchSettings({ sortField: sortFieldValue })
  }
  $: if (settings.sortDirection !== sortDirectionValue) {
    patchSettings({ sortDirection: sortDirectionValue })
  }
  $: if (settings.density !== densityValue) {
    patchSettings({ density: densityValue })
  }
  $: if (settings.themeMode !== themeModeValue) {
    patchSettings({ themeMode: themeModeValue })
  }
  $: if (settings.highContrast !== highContrastValue) {
    patchSettings({ highContrast: highContrastValue })
  }
  $: if (settings.archiveName !== archiveNameValue) {
    patchSettings({ archiveName: archiveNameValue })
  }
  $: if (settings.archiveLevel !== archiveLevelValue) {
    patchSettings({ archiveLevel: archiveLevelValue })
  }
  $: if (settings.openDestAfterExtract !== openDestAfterExtractValue) {
    patchSettings({ openDestAfterExtract: openDestAfterExtractValue })
  }
  $: if (settings.videoThumbs !== videoThumbsValue) {
    patchSettings({ videoThumbs: videoThumbsValue })
  }
  $: if (settings.cloudThumbs !== cloudThumbsValue) {
    patchSettings({ cloudThumbs: cloudThumbsValue })
  }
  $: if (settings.cloudEnabled !== cloudEnabledValue && cloudEnabledValue !== lastAppliedCloudEnabledValue) {
    patchSettings({ cloudEnabled: cloudEnabledValue })
    lastAppliedCloudEnabledValue = cloudEnabledValue
  }
  $: if (settings.hardwareAcceleration !== hardwareAccelerationValue) {
    patchSettings({ hardwareAcceleration: hardwareAccelerationValue })
  }
  $: if (settings.ffmpegPath !== ffmpegPathValue) {
    patchSettings({ ffmpegPath: ffmpegPathValue })
  }
  $: if (settings.thumbCacheMb !== thumbCacheMbValue) {
    patchSettings({ thumbCacheMb: thumbCacheMbValue })
  }
  $: if (settings.mountsPollMs !== mountsPollMsValue) {
    patchSettings({ mountsPollMs: mountsPollMsValue })
  }
  $: if (settings.doubleClickMs !== doubleClickMsValue) {
    patchSettings({ doubleClickMs: doubleClickMsValue })
  }
  $: if (settings.logLevel !== logLevelValue) {
    patchSettings({ logLevel: logLevelValue })
  }
  $: if (settings.scrollbarWidth !== scrollbarWidthValue) {
    patchSettings({ scrollbarWidth: scrollbarWidthValue })
  }
  $: if (rclonePathValue !== lastAppliedRclonePathValue) {
    patchSettings({ rclonePath: rclonePathValue })
    lastAppliedRclonePathValue = rclonePathValue
  }
  $: {
    const remotes = cloudSetupStatus?.supportedRemotes ?? []
    if (remotes.length === 0) {
      selectedProbeRemoteId = ''
      cloudProbeStatus = null
      cloudProbeError = ''
    } else if (!remotes.some((remote) => remote.id === selectedProbeRemoteId)) {
      selectedProbeRemoteId = remotes[0]?.id ?? ''
      cloudProbeStatus = null
      cloudProbeError = ''
    }
  }
  $: if (cloudProbeStatus && cloudProbeStatus.remote.id !== selectedProbeRemoteId) {
    cloudProbeStatus = null
    cloudProbeError = ''
  }
  $: if (cloudSetupStatus?.state !== 'ready') {
    cloudProbeStatus = null
    cloudProbeError = ''
  }
  $: {
    if (open && !wasOpen) {
      void refreshCloudSetupStatus()
    } else if (!open && wasOpen) {
      void rclonePathBlurRefresh.flush()
    }
    wasOpen = open
  }

  $: {
    $needle
    shortcuts
    settings
    filterModel = buildFilterModel(settings)
  }

  const handleRestoreDefaults = () => {
    requestRestoreDefaults()
  }

  const handleConfirmRestoreDefaults = async () => {
    await confirmRestoreDefaults((next) => {
      settings = next
    })
  }

  onMount(() => {
    const listener = (e: KeyboardEvent) => {
      // Nested dialogs own their Escape/focus handling. The capture listener
      // must not close Settings before their ComboBox or confirmation sees it.
      // A busy child may remove the focused button, leaving the event on body.
      const settingsOverlay = document.querySelector('.settings-modal')?.parentElement
      if (settingsOverlay?.querySelector('.overlay')) return
      const dialog = e.target instanceof Element ? e.target.closest('[role="dialog"]') : null
      if (dialog && !dialog.classList.contains('settings-modal')) return
      handleWindowKeydown(e, open)
    }
    window.addEventListener('keydown', listener, { capture: true })
    return () => {
      destroyed = true
      void rclonePathBlurRefresh.flush()
      window.removeEventListener('keydown', listener, { capture: true } as any)
    }
  })

</script>

{#if open}
  <ModalShell
    title={null}
    open={open}
    onClose={onClose}
    modalClass="settings-modal"
    modalWidth="720px"
    initialFocusSelector=".settings-filter"
  >
    <svelte:fragment slot="header">
      <div class="settings-header">
        <h2>Settings</h2>
        <TextField
          className="settings-filter"
          type="search"
          aria-label="Filter settings"
          placeholder="Filter settings"
          bind:value={$filter}
        />
        <button type="button" class="restore-btn" on:click={handleRestoreDefaults}>Restore defaults</button>
      </div>
    </svelte:fragment>

    <div class="settings-panel single modal-scroll">
      <div class="form-rows settings-table">
        <GeneralSection
          show={filterModel.showGeneral}
          showDefaultViewRow={filterModel.showDefaultViewRow}
          showFoldersFirstRow={filterModel.showFoldersFirstRow}
          showShowHiddenRow={filterModel.showShowHiddenRow}
          showHiddenFilesLastRow={filterModel.showHiddenFilesLastRow}
          showStartDirRow={filterModel.showStartDirRow}
          showConfirmDeleteRow={filterModel.showConfirmDeleteRow}
          hiddenFilesLastDisabled={filterModel.hiddenFilesLastDisabled}
          {settings}
          onPatch={patchSettings}
          {onChangeDefaultView}
          {onToggleFoldersFirst}
          {onToggleShowHidden}
          {onToggleHiddenFilesLast}
          {onChangeStartDir}
          {onToggleConfirmDelete}
        />

        <SortingSection
          show={filterModel.showSorting}
          showSortFieldRow={filterModel.showSortFieldRow}
          showSortDirectionRow={filterModel.showSortDirectionRow}
          {settings}
          onPatch={patchSettings}
          {onChangeSortField}
          {onChangeSortDirection}
        />

        <AppearanceSection
          show={filterModel.showAppearance}
          showDensityRow={filterModel.showDensityRow}
          showThemeModeRow={filterModel.showThemeModeRow}
          {settings}
          systemThemeName={systemThemeNameValue}
          onPatch={patchSettings}
          {onChangeDensity}
          {onChangeThemeMode}
        />

        <ArchivesSection
          show={filterModel.showArchives}
          showArchiveNameRow={filterModel.showArchiveNameRow}
          showArchiveLevelRow={filterModel.showArchiveLevelRow}
          showAfterExtractRow={filterModel.showAfterExtractRow}
          showRarNoteRow={filterModel.showRarNoteRow}
          {settings}
          onPatch={patchSettings}
          {onChangeArchiveName}
          {onChangeArchiveLevel}
          {onToggleOpenDestAfterExtract}
        />

        <ThumbnailsSection
          show={filterModel.showThumbnails}
          showVideoThumbsRow={filterModel.showVideoThumbsRow}
          showCloudThumbsRow={filterModel.showCloudThumbsRow}
          showFfmpegPathRow={filterModel.showFfmpegPathRow}
          showThumbCacheRow={filterModel.showThumbCacheRow}
          thumbsDisabled={filterModel.thumbsDisabled}
          {settings}
          onPatch={patchSettings}
          {onToggleVideoThumbs}
          {onToggleCloudThumbs}
          {onChangeFfmpegPath}
          {onChangeThumbCacheMb}
        />

        <ShortcutsSection
          show={filterModel.showShortcuts}
          shortcutColumns={filterModel.shortcutColumns}
          shortcutCaptureId={$shortcutCaptureId}
          shortcutCaptureBusy={$shortcutCaptureBusy}
          shortcutCaptureError={$shortcutCaptureError}
          onBeginShortcutCapture={beginShortcutCapture}
          onCancelShortcutCapture={cancelShortcutCapture}
        />

        <PerformanceSection
          show={filterModel.showPerformance}
          showHardwareAccelerationRow={filterModel.showHardwareAccelerationRow}
          showMountsPollRow={filterModel.showMountsPollRow}
          {settings}
          onPatch={patchSettings}
          {onToggleHardwareAcceleration}
          {onChangeMountsPollMs}
        />

        <InteractionSection
          show={filterModel.showInteraction}
          showDoubleClickRow={filterModel.showDoubleClickRow}
          {settings}
          onPatch={patchSettings}
          {onChangeDoubleClickMs}
        />

        <DataSection
          show={filterModel.showData}
          clearBusy={$clearBusy}
          clearTarget={$clearTarget}
          onRequestClear={requestClear}
        />

        <AccessibilitySection
          show={filterModel.showAccessibility}
          showHighContrastRow={filterModel.showHighContrastRow}
          showScrollbarWidthRow={filterModel.showScrollbarWidthRow}
          {settings}
          onPatch={patchSettings}
          {onToggleHighContrast}
          {onChangeScrollbarWidth}
        />

        <CloudSection
          show={filterModel.showCloud}
          {activityApi}
          showCloudEnabledRow={filterModel.showCloudEnabledRow}
          showRclonePathRow={filterModel.showRclonePathRow}
          {settings}
          {cloudSetupStatus}
          {cloudSetupStatusBusy}
          {cloudSetupStatusError}
          {selectedProbeRemoteId}
          {cloudProbeStatus}
          {cloudProbeBusy}
          {cloudProbeError}
          onPatch={patchSettings}
          onToggleCloudEnabled={handleCloudEnabledChange}
          onChangeRclonePath={handleRclonePathBlur}
          onSelectProbeRemote={(value) => {
            selectedProbeRemoteId = value
          }}
          onRunCloudProbe={handleRunCloudProbe}
        />

        <AdvancedSection
          show={filterModel.showAdvanced}
          showLogLevelRow={filterModel.showLogLevelRow}
          {settings}
          onPatch={patchSettings}
          {onChangeLogLevel}
        />
      </div>
    </div>
  </ModalShell>

  <ConfirmActionModal
    open={$clearTarget !== null}
    title={$clearDialog?.title ?? 'Confirm action'}
    message={$clearDialogMessage}
    confirmLabel={$clearDialog?.confirmLabel ?? 'Confirm'}
    cancelLabel="Cancel"
    danger={true}
    busy={$clearBusy}
    onConfirm={() => void confirmClear()}
    onCancel={cancelClear}
  />

  <ConfirmActionModal
    open={$restoreDefaultsOpen}
    title={restoreDefaultsCopy.title}
    message={$restoreDefaultsDialogMessage}
    confirmLabel={restoreDefaultsCopy.confirmLabel}
    cancelLabel="Cancel"
    danger={true}
    busy={$restoreDefaultsBusy}
    onConfirm={() => void handleConfirmRestoreDefaults()}
    onCancel={cancelRestoreDefaults}
  />
{/if}
