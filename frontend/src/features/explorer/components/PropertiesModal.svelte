<script lang="ts">
  import Checkbox from '../../../shared/ui/Checkbox.svelte'
  import ModalShell from '../../../shared/ui/ModalShell.svelte'
  import VolumeUsageSummary from './VolumeUsageSummary.svelte'
  import { canEditAccess, permissionRestrictionMessage, type PermissionsState, type VolumeUsageState } from '../modals/propertiesModal'
  import ComboBox, { type ComboOption } from '../../../shared/ui/ComboBox.svelte'
  import { visibleText } from '../../../shared/ui/visibleText'
  import { fullNameTooltip } from '../helpers/fullNameTooltip'
  import { normalizePath, parentPath } from '../utils'
  import { cloudDisplayPath } from '../cloudPaths'
  import type { Entry, Partition } from '../model/types'
  import { isMtpPartition, isUnmountedPartition, isUnmountedUsb } from '../services/drives.service'
  export let open = false
  export let entry: Entry | null = null
  export let partition: Partition | null = null
  export let volumeUsage: VolumeUsageState = { data: null, loading: false, error: null }
  export let count = 1
  export let size: number | null = null
  export let deepCount: number | null = null
  export let onClose: () => void = () => {}
  export let formatSize: (size?: number | null) => string = () => ''
  type ExtraField = { key: string; label: string; value: string }
  type ExtraSection = { id: string; title: string; fields: ExtraField[] }
  export let extraMetadataLoading = false
  export let extraMetadataError: string | null = null
  export let extraMetadata: { kind: string; sections: ExtraSection[] } | null = null
  export let permissionsLoading = false
  export let permissionsApplying = false
  export let ownershipApplying = false
  export let ownershipError: string | null = null
  export let ownershipUsers: string[] = []
  export let ownershipGroups: string[] = []
  export let ownershipOptionsLoading = false
  export let ownershipOptionsError: string | null = null
  type HiddenBit = boolean | 'mixed' | null
  const scopes = ['owner', 'group', 'other'] as const
  type Scope = (typeof scopes)[number]
  const tabs = ['basic', 'extra', 'ownership', 'permissions'] as const
  type Tab = (typeof tabs)[number]
  $: visibleTabs = partition ? tabs.filter((tab) => tab !== 'extra') : tabs
  $: phone = partition !== null && isMtpPartition(partition)
  $: unmounted = partition !== null && isUnmountedPartition(partition.path)
  $: drivePath = partition ? (isUnmountedUsb(partition.path) ? partition.path.slice('usb-volume://'.length) : partition.path) : ''
  export let permissions: PermissionsState | null = null
  export let hidden: HiddenBit = null
  export let mutationsLocked = false
  export let onToggleAccess: (
    scope: Scope,
    key: 'read' | 'write' | 'exec',
    next: boolean
  ) => void = () => {}
  export let onToggleHidden: (next: boolean) => void | Promise<void> = () => {}
  export let onActivateExtra: () => void = () => {}
  export let onSetOwnership: (owner: string, group: string) => void | Promise<void> = () => {}
  export let onCopyParentFolder: () => void | Promise<void> = () => {}

  const tabLabels = {
    basic: 'Basic',
    extra: 'Extra',
    ownership: 'Ownership',
    permissions: 'Permissions',
  } as const
  const accessLabels: Record<Scope, string> = {
    owner: 'Owner',
    group: 'Group',
    other: 'Other users',
  }
  const principalLabel = (value: string | null | undefined) => {
    if (!value) return '—'
    return value === 'mixed' ? 'Mixed' : value
  }
  const editablePrincipal = (value: string | null | undefined) => {
    if (!value || value === 'mixed') return ''
    return value
  }
  const principalPlaceholder = (value: string | null | undefined) => {
    if (value === 'mixed') return 'Mixed'
    return value ?? ''
  }
  const toPrincipalOptions = (values: string[]): ComboOption[] =>
    values.map((value) => ({ value, label: value }))
  const ensurePrincipalOption = (
    options: ComboOption[],
    current: string | null | undefined,
    selected: string,
  ): ComboOption[] => {
    const normalizedCurrent = editablePrincipal(current).trim()
    const normalizedSelected = selected.trim()
    const merged = [...options]
    for (const candidate of [normalizedCurrent, normalizedSelected]) {
      if (!candidate) continue
      if (merged.some((option) => option.value === candidate)) continue
      merged.unshift({ value: candidate, label: candidate })
    }
    return merged
  }
  const applyOwnership = () => {
    void onSetOwnership(ownerInput, groupInput)
  }
  const parentFolderDisplayName = (path: string): string => {
    const normalized = normalizePath(path)
    if (!normalized) return '—'
    if (normalized === '/') return '/'
    if (/^[A-Za-z]:\/$/.test(normalized)) return normalized
    const idx = normalized.lastIndexOf('/')
    if (idx < 0) return normalized
    const name = normalized.slice(idx + 1)
    return name || normalized
  }

  // Shown until the change is done; then the box follows what the item really is.
  let requestedHidden: boolean | null = null
  const toggleHidden = async (next: boolean) => {
    requestedHidden = next
    try {
      await onToggleHidden(next)
    } finally {
      requestedHidden = null
    }
  }

  $: actualHidden =
    hidden !== null ? hidden : entry ? (entry.hidden === true || entry.name.startsWith('.')) : false
  $: hiddenBit = requestedHidden ?? actualHidden
  $: parentFolderPath = entry ? cloudDisplayPath(parentPath(entry.path)) : ''
  $: parentFolderLabel = parentFolderDisplayName(parentFolderPath)

  let activeTab: Tab = 'basic'
  let wasOpen = false
  let ownershipInputsInitialized = false
  let ownerInput = ''
  let groupInput = ''
  $: ownerOptions = ensurePrincipalOption(
    toPrincipalOptions(ownershipUsers),
    permissions?.ownerName,
    ownerInput,
  )
  $: groupOptions = ensurePrincipalOption(
    toPrincipalOptions(ownershipGroups),
    permissions?.groupName,
    groupInput,
  )
  const switchTab = (tab: Tab) => {
    activeTab = tab
    if (tab === 'extra') onActivateExtra()
  }
  $: {
    if (open && !wasOpen) {
      activeTab = 'basic'
      ownershipInputsInitialized = false
      ownerInput = ''
      groupInput = ''
    }
    if (!open && wasOpen) {
      requestedHidden = null
      ownershipInputsInitialized = false
      ownerInput = ''
      groupInput = ''
    }
    if (open && permissions && !ownershipInputsInitialized) {
      ownerInput = editablePrincipal(permissions.ownerName)
      groupInput = editablePrincipal(permissions.groupName)
      ownershipInputsInitialized = true
    }
    wasOpen = open
  }
</script>

{#if open}
  <ModalShell open={open} onClose={onClose} accessibleName="Properties" modalClass="properties-modal" modalWidth="392px">
    <svelte:fragment slot="header">
      <div class="properties-header-block">
        <div class="properties-header-title">Properties</div>
        <div class="tabs">
          {#each visibleTabs as tab}
            <button
              type="button"
              class:selected={activeTab === tab}
              aria-pressed={activeTab === tab}
              on:click={() => switchTab(tab)}
            >
              {tabLabels[tab]}
            </button>
          {/each}
        </div>
      </div>
    </svelte:fragment>

    {#if activeTab === 'basic'}
      <div class="rows basic-rows" class:multi-basic={count > 1}>
        {#if count === 1 && entry}
          <div class="row"><span class="label">Name</span><span class="value">{visibleText(entry.name)}</span></div>
          {#if partition}
            <div class="row"><span class="label">Type</span><span class="value">{phone ? 'Phone (MTP)' : partition.removable ? 'Removable drive' : 'Volume'}</span></div>
            <div class="row"><span class="label">Filesystem</span><span class="value">{partition.fs || 'Unknown'}</span></div>
            <div class="row"><span class="label">Status</span><span class="value">{unmounted ? 'Not mounted' : 'Mounted'}</span></div>
            <div class="row">
              <span class="label">{unmounted ? 'Device' : 'Mount point'}</span>
              <span class="value">{visibleText(drivePath)}</span>
            </div>
          {:else}
          <div class="row">
            <span class="label">Parent folder</span>
            <span class="value parent-folder-value">
              <span class="parent-folder-text" use:fullNameTooltip={() => parentFolderPath}>{visibleText(parentFolderLabel)}</span>
              <button
                type="button"
                class="secondary icon-btn"
                aria-label="Copy parent folder path"
                use:fullNameTooltip={'Copy path'}
                on:click={() => void onCopyParentFolder()}
              >
                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
                  <rect x="9" y="9" width="13" height="13"></rect>
                  <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path>
                </svg>
              </button>
            </span>
          </div>
          <div class="row"><span class="label">Type</span><span class="value">{entry.kind}</span></div>
          {/if}
        {/if}

        {#if !partition}
        <div class="row">
          <span class="label">Size</span>
          <span class="value">
            {#if size !== null && size !== undefined}
              {formatSize(size)}{#if deepCount !== null} {' '}({deepCount} {deepCount === 1 ? 'item' : 'items'}){/if}
            {:else}
              —{#if deepCount !== null} {' '}({deepCount} {deepCount === 1 ? 'item' : 'items'}){/if}
            {/if}
          </span>
        </div>

        {#if count === 1 && entry}
          <div class="row">
            <span class="label">Accessed</span>
            <span class="value">{entry.kind === 'file' ? entry.accessed ?? '—' : '—'}</span>
          </div>
          <div class="row"><span class="label">Modified</span><span class="value">{entry.modified ?? '—'}</span></div>
          <div class="row"><span class="label">Created</span><span class="value">{entry.created ?? '—'}</span></div>
        {/if}
        <div class="row">
          <span class="label">Hidden</span>
          <span class="value" use:fullNameTooltip={'Hidden attribute'}>
            <Checkbox
              className="properties-toggle"
              checked={hiddenBit === true}
              indeterminate={hiddenBit === 'mixed'}
              ariaLabel="Hidden attribute"
              disabled={mutationsLocked || requestedHidden !== null}
              on:change={(e) => void toggleHidden((e.target as HTMLInputElement).checked)}
            />
          </span>
        </div>
        {/if}
      </div>
      {#if partition && !phone}
        <VolumeUsageSummary usage={volumeUsage} capacity={partition.sizeBytes} {unmounted} />
      {/if}
    {:else if activeTab === 'extra'}
      {#if count !== 1}
        <div class="rows status-rows">
          <div class="row"><span class="label">Extra</span><span class="value">Select one item to view extra metadata</span></div>
        </div>
      {:else if extraMetadataLoading}
        <div class="rows status-rows">
          <div class="row"><span class="label">Extra</span><span class="value">Loading…</span></div>
        </div>
      {:else if extraMetadataError}
        <div class="rows status-rows">
          <div class="row"><span class="label">Extra</span><span class="value">Failed to load: {visibleText(extraMetadataError)}</span></div>
        </div>
      {:else if extraMetadata && extraMetadata.sections.length > 0}
        {#each extraMetadata.sections as section (section.id)}
          <div class="section extra-section">
            <div class="rows">
              {#each section.fields as field (field.key)}
                <div class="row">
                  <span class="label">{field.label}</span>
                  <span class="value">{visibleText(field.value, { keepLineBreaks: true }) || '—'}</span>
                </div>
              {/each}
            </div>
          </div>
        {/each}
      {:else}
        <div class="rows status-rows">
          <div class="row"><span class="label">Extra</span><span class="value">No extra metadata available</span></div>
        </div>
      {/if}
    {:else if activeTab === 'ownership'}
      {#if phone}
        <p>Ownership is managed by the phone. MTP does not expose Linux ownership settings.</p>
      {:else if unmounted}
        <p>Mount the drive to view ownership.</p>
      {:else if permissionsLoading}
        <div class="rows status-rows">
          <div class="row"><span class="label">Ownership</span><span class="value">Loading…</span></div>
        </div>
      {:else if permissions}
        <div class="permissions-panel">
          <div class="rows ownership">
            {#if permissions.ownershipSupported}
              <div class="row">
                <span class="label" id="properties-owner-label">User</span>
                <span class="value">
                  <ComboBox
                    options={ownerOptions}
                    value={ownerInput}
                    placeholder={principalPlaceholder(permissions.ownerName)}
                    ariaLabelledby="properties-owner-label"
                    fixedDropdown
                    searchable={true}
                    searchPlaceholder="Search users"
                    emptyLabel={ownershipOptionsLoading ? 'Loading users…' : 'No users found'}
                    noMatchesLabel="No matching users"
                    disabled={ownershipApplying || mutationsLocked}
                    on:change={(e) => (ownerInput = e.detail as string)}
                  />
                </span>
              </div>
              <div class="row">
                <span class="label" id="properties-group-label">Group</span>
                <span class="value">
                  <ComboBox
                    options={groupOptions}
                    value={groupInput}
                    placeholder={principalPlaceholder(permissions.groupName)}
                    ariaLabelledby="properties-group-label"
                    fixedDropdown
                    searchable={true}
                    searchPlaceholder="Search groups"
                    emptyLabel={ownershipOptionsLoading ? 'Loading groups…' : 'No groups found'}
                    noMatchesLabel="No matching groups"
                    disabled={ownershipApplying || mutationsLocked}
                    on:change={(e) => (groupInput = e.detail as string)}
                  />
                </span>
              </div>
              <div class="row">
                <span class="label" aria-hidden="true"></span>
                <span class="value ownership-controls">
                  <button
                    type="button"
                    class="ownership-apply-button properties-action-button"
                    on:click={applyOwnership}
                    disabled={ownershipApplying || mutationsLocked}
                  >
                    {ownershipApplying ? 'Applying…' : 'Apply ownership'}
                  </button>
                  {#if ownershipError}
                    <span class="ownership-error" role="alert">{visibleText(ownershipError)}</span>
                  {:else if ownershipOptionsError}
                    <span class="ownership-hint">Failed to load users/groups: {ownershipOptionsError}</span>
                  {:else if ownershipOptionsLoading}
                    <span class="ownership-hint">Loading users/groups…</span>
                  {/if}
                </span>
              </div>
            {:else}
              <div class="row"><span class="label">User</span><span class="value">{principalLabel(permissions.ownerName)}</span></div>
              <div class="row"><span class="label">Group</span><span class="value">{principalLabel(permissions.groupName)}</span></div>
              <div class="row">
                <span class="label" aria-hidden="true"></span>
                <span class="value ownership-hint">{permissions.restriction ? permissionRestrictionMessage(permissions.restriction, true) : 'Changing user/group is not supported on this platform.'}</span>
              </div>
            {/if}
          </div>
        </div>
      {:else}
        <div class="rows status-rows">
          <div class="row"><span class="label">Ownership</span><span class="value">Not available</span></div>
        </div>
      {/if}
    {:else if activeTab === 'permissions'}
      {#if phone}
        <p>Access is controlled on the phone. Unlock it and allow File transfer (MTP).</p>
      {:else if unmounted}
        <p>Mount the drive to view permissions.</p>
      {:else if permissionsLoading}
        <div class="rows status-rows">
          <div class="row"><span class="label">Permissions</span><span class="value">Loading…</span></div>
        </div>
      {:else if permissions}
        {#if permissions.accessSupported}
          <div class="permissions-panel">
            <div class="access">
              <div class="cell head"></div>
              <div class="cell head">Read</div>
              <div class="cell head">Write</div>
              <div class="cell head">Exec</div>
              {#each scopes as scope (scope)}
                {#if permissions[scope]}
                  <div class="cell label">{accessLabels[scope]}</div>
                  <div class="cell checkbox-cell">
                    <Checkbox
                      className="properties-access-checkbox"
                      checked={permissions[scope].read === true}
                      indeterminate={permissions[scope].read === 'mixed'}
                      ariaLabel={`${accessLabels[scope]} read permission`}
                      disabled={mutationsLocked || permissionsApplying || !canEditAccess(permissions, scope, 'read')}
                      on:change={(e) =>
                        onToggleAccess(scope, 'read', (e.target as HTMLInputElement).checked)}
                    />
                  </div>
                  <div class="cell checkbox-cell">
                    <Checkbox
                      className="properties-access-checkbox"
                      checked={permissions[scope].write === true}
                      indeterminate={permissions[scope].write === 'mixed'}
                      ariaLabel={`${accessLabels[scope]} write permission`}
                      disabled={mutationsLocked || permissionsApplying || !canEditAccess(permissions, scope, 'write')}
                      on:change={(e) =>
                        onToggleAccess(scope, 'write', (e.target as HTMLInputElement).checked)}
                    />
                  </div>
                  <div class="cell checkbox-cell">
                    <Checkbox
                      className="properties-access-checkbox"
                      checked={permissions[scope].exec === true}
                      indeterminate={permissions[scope].exec === 'mixed'}
                      ariaLabel={`${accessLabels[scope]} execute permission`}
                      disabled={mutationsLocked || permissionsApplying || !canEditAccess(permissions, scope, 'exec')}
                      on:change={(e) =>
                        onToggleAccess(scope, 'exec', (e.target as HTMLInputElement).checked)}
                    />
                  </div>
                {/if}
              {/each}
            </div>
            {#if permissions.restriction}
              <p class="permission-hint">{permissionRestrictionMessage(permissions.restriction)}</p>
            {/if}
          </div>
        {:else}
          <div class="rows status-rows permissions-status">
            <div class="row">
              <span class="label">Permissions</span>
              <span class="value">Not available for one or more selected items</span>
            </div>
          </div>
        {/if}
      {:else}
        <div class="rows status-rows">
          <div class="row"><span class="label">Permissions</span><span class="value">Not available</span></div>
        </div>
      {/if}
    {/if}

    {#if partition && !phone && !unmounted && !permissions?.restriction && (activeTab === 'ownership' || activeTab === 'permissions')}
      <p>Changes apply only to the drive’s root folder, not its contents.</p>
    {/if}
  </ModalShell>
{/if}

<style>
  /* Styling is inherited from global modal rules in app.css */
  :global(.modal.properties-modal) {
    padding-bottom: calc(var(--modal-padding) + 8px);
  }

  :global(.modal.properties-modal > header) {
    width: 100%;
  }

  .rows {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    row-gap: var(--properties-row-gap);
    column-gap: var(--properties-col-gap);
    align-items: baseline;
    width: fit-content;
    max-width: 100%;
    margin-inline: auto;
  }

  .basic-rows.multi-basic {
    min-width: min(100%, 260px);
  }

  .row {
    display: contents;
  }

  .label {
    color: var(--fg-muted);
    font-weight: 600;
    text-align: right;
    line-height: var(--modal-line-height);
  }

  .value {
    overflow-wrap: anywhere;
    line-height: var(--modal-line-height);
  }

  .value :global(.checkbox-field.properties-toggle) {
    grid-template-columns: auto;
  }

  .parent-folder-value {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  .parent-folder-text {
    min-width: 0;
  }

  .access {
    margin-top: 0;
    display: grid;
    grid-template-columns: max-content repeat(3, 64px);
    row-gap: var(--properties-access-row-gap);
    column-gap: 8px;
    align-items: center;
    width: max-content;
    margin-inline: auto;
  }

  .checkbox-cell {
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .checkbox-cell :global(.checkbox-field.properties-access-checkbox) {
    grid-template-columns: auto;
  }

  .ownership {
    margin: 0;
    width: fit-content;
    max-width: 100%;
    grid-template-columns: max-content minmax(0, 1fr);
    row-gap: var(--properties-ownership-row-gap);
    column-gap: var(--properties-ownership-col-gap);
  }

  .permissions-panel {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--properties-panel-gap);
    margin-top: var(--properties-panel-margin-top);
    width: 100%;
  }

  .properties-header-block {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 12px;
    width: fit-content;
    max-width: 100%;
    margin-inline: auto;
  }

  .properties-header-title {
    font: inherit;
    line-height: inherit;
  }

  .properties-header-block .tabs {
    margin-bottom: 6px;
  }

  .ownership .label {
    text-align: left;
    justify-self: start;
    min-width: 0;
  }

  .ownership .value {
    justify-self: start;
    min-width: 0;
  }

  .ownership :global(.combo) {
    width: var(--properties-ownership-input-width);
    max-width: min(var(--properties-ownership-input-max-width), 100%);
  }

  .ownership :global(.combo-list) {
    max-height: calc(var(--modal-input-min-height) * 5.2);
  }

  .ownership-controls {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--properties-ownership-controls-gap);
    max-width: 100%;
  }

  .ownership-hint,
  .permission-hint {
    color: var(--fg-muted);
    font-size: var(--properties-ownership-meta-font-size);
  }

  .ownership-error {
    color: var(--danger);
    font-size: var(--properties-ownership-meta-font-size);
    display: block;
    max-width: 100%;
    white-space: normal;
    overflow-wrap: anywhere;
    word-break: break-word;
  }

  .properties-action-button {
    padding: var(--properties-apply-button-padding-y) var(--properties-apply-button-padding-x);
    min-height: var(--properties-apply-button-min-height);
    font-size: var(--properties-apply-button-font-size);
  }

  .permissions-status {
    margin-top: 0;
  }

  .status-rows {
    margin-top: var(--properties-status-margin-top);
  }

  .extra-section + .extra-section {
    margin-top: var(--properties-section-margin-top);
  }

  .access .cell {
    display: flex;
    align-items: center;
    gap: var(--properties-access-cell-gap);
    justify-content: center;
  }

  .access .cell.head {
    font-weight: 600;
    white-space: nowrap;
    justify-content: center;
  }

  .access .cell.label {
    justify-content: flex-start;
    text-align: left;
    white-space: nowrap;
    justify-self: start;
    padding-right: 0;
  }

  /* Not a container query: that would make the dialog the frame of reference for the fixed lists. */
  @media (max-width: 370px) {
    .tabs {
      display: grid;
      grid-template-columns: repeat(2, minmax(0, 1fr));
      width: 100%;
      justify-content: stretch;
    }

    .tabs button {
      width: 100%;
      min-width: 0;
    }

    .rows {
      grid-template-columns: 1fr;
      width: 100%;
      margin-inline: 0;
    }

    .label {
      text-align: left;
    }

    .ownership {
      grid-template-columns: 1fr;
      width: 100%;
      column-gap: 0;
    }

    .permissions-panel {
      align-items: stretch;
    }

    .ownership .label {
      min-width: 0;
    }

    .ownership .value {
      width: 100%;
    }

    .ownership :global(.combo) {
      width: 100%;
      max-width: none;
    }

    .ownership-controls {
      width: 100%;
    }

    .ownership-apply-button {
      width: 100%;
    }

    .properties-header-block {
      width: 100%;
    }
  }
</style>
