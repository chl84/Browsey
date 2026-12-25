import { normalizeError } from '@/shared/lib/error'
import { invoke } from '@/shared/lib/tauri'

export type CloudProviderKind = 'onedrive' | 'gdrive' | 'nextcloud'
export type CloudEntryKind = 'file' | 'dir'

export type CloudCapabilities = {
  canList: boolean
  canMkdir: boolean
  canDelete: boolean
  canRename: boolean
  canMove: boolean
  canCopy: boolean
  canTrash: boolean
  canUndo: boolean
  canPermissions: boolean
  canCreateFile?: boolean
  canOpenWith?: boolean
  canArchive?: boolean
  canAdvancedRename?: boolean
  canExternalCopy?: boolean
}

export type CloudRemote = {
  id: string
  label: string
  provider: CloudProviderKind
  rootPath: string
  capabilities: CloudCapabilities
}

export type CloudRootSelection = {
  remote: CloudRemote
  rootPath: string
  isRemoteRoot: boolean
}

export type CloudEntry = {
  name: string
  path: string
  kind: CloudEntryKind
  size: number | null
  modified: string | null
  capabilities: CloudCapabilities
}

export type CloudConflictInfo = {
  src: string
  target: string
  exists: boolean
  isDir: boolean
}

export type CloudSetupState =
  | 'ready'
  | 'binary_missing'
  | 'invalid_binary_path'
  | 'config_read_failed'
  | 'runtime_unusable'
  | 'no_supported_remotes'
  | 'discovery_failed'

export type CloudSetupStatus = {
  state: CloudSetupState
  configuredPath: string | null
  resolvedBinaryPath: string | null
  detectedRemoteCount: number
  supportedRemoteCount: number
  unsupportedRemoteCount: number
  supportedRemotes: CloudRemote[]
}

export type CloudProbeState =
  | 'ok'
  | 'binary_missing'
  | 'invalid_config'
  | 'auth_required'
  | 'timeout'
  | 'network_error'
  | 'rate_limited'
  | 'permission_denied'
  | 'cancelled'
  | 'task_failed'
  | 'unknown_error'

export type CloudProbeRecommendation = 'healthy_rc' | 'healthy_cli_only' | 'probe_failed'

export type CloudProbePathStatus = {
  ok: boolean
  state: CloudProbeState
  message: string
  elapsedMs: number
}

export type CloudRemoteProbeStatus = {
  remote: CloudRemote
  rc: CloudProbePathStatus
  cli: CloudProbePathStatus
  recommendation: CloudProbeRecommendation
}

export type CloudWriteOptions = {
  overwrite?: boolean
  prechecked?: boolean
  progressEvent?: string
}

export type CloudWorkingCopy = {
  id: string
  sourcePath: string
  localPath: string
  originalSize: number | null
  originalModified: string | null
  originalHash: string
  createdAt: number
  dirty: boolean
  uploadedPath: string | null
  autoSave?: boolean
  saveStatus?: CloudSaveStatus
  saveMessage?: string | null
}

export type CloudSaveStatus = 'manual' | 'saved' | 'pending' | 'uploading' | 'conflict' | 'error' | 'paused' | 'unsupported'
export type CloudWorkingCopyDetails = CloudWorkingCopy & {
  storageBytes: number
  cleanupBlockedReason: string | null
}
export type CloudWorkingCopyOverview = {
  copies: CloudWorkingCopyDetails[]
  storageBytes: number
  incomplete: boolean
  retainedEntries: number
}
export type CloudWorkingCopyCleanupResult = {
  removedIds: string[]
  skipped: Array<{ id: string; reason: string }>
}
export const cloudWorkingCopyOverview = () => invoke<CloudWorkingCopyOverview>('cloud_working_copy_overview')
export const removeCloudWorkingCopies = (ids: string[], editorsClosed: boolean) =>
  invoke<CloudWorkingCopyCleanupResult>('remove_cloud_working_copies', { ids, editorsClosed })
export const discardCloudWorkingCopy = (id: string) => invoke<void>('discard_cloud_working_copy', { id })
export type CloudWritebackStatus = {
  id: string
  name: string
  sourcePath: string
  status: CloudSaveStatus
  message: string | null
  bytes: number
  total: number
  sequence: number
  saveCompleted: boolean
}
export const cloudWritebackStatuses = () => invoke<CloudWritebackStatus[]>('cloud_writeback_statuses')
export const saveCloudWorkingCopy = (id: string, progressEvent?: string) =>
  invokeCloud<CloudWorkingCopy>('save_cloud_working_copy', { id, progressEvent })
export const setCloudWorkingCopyAutoSave = (id: string, enabled: boolean) =>
  invokeCloud<CloudWorkingCopy>('set_cloud_working_copy_auto_save', { id, enabled })

export const listCloudWorkingCopies = () =>
  invoke<CloudWorkingCopy[]>('list_cloud_working_copies')

export const prepareCloudWorkingCopy = (path: string, progressEvent?: string) =>
  invokeCloud<CloudWorkingCopy>('prepare_cloud_working_copy', { path, progressEvent })

export const uploadCloudWorkingCopy = (id: string, progressEvent?: string) =>
  invoke<{ path: string; sourceChanged: boolean }>('upload_cloud_working_copy', { id, progressEvent })

const userCloudErrorMessage = (code: string | undefined, message: string) => {
  switch (code) {
    case 'binary_missing':
      return 'Cloud support requires rclone to be installed and available in PATH'
    case 'invalid_config':
      return 'The configured cloud remote is missing or invalid in rclone'
    case 'cloud_disabled':
      return 'Cloud folders via rclone are disabled in Settings'
    case 'cancelled':
      return 'Cloud operation cancelled'
    case 'auth_required':
      return 'Cloud authentication is required or has expired. Reconnect the rclone remote and try again'
    case 'rate_limited':
      return 'Cloud provider rate limit reached. Wait a bit and try again'
    case 'timeout':
      return 'Cloud operation timed out. Check the network connection and try again'
    case 'network_error':
      return 'Cloud connection failed. Check the network and try again'
    case 'tls_certificate_error':
      return 'Cloud TLS certificate validation failed. Check the server certificate or trust settings and try again'
    case 'destination_exists':
      return 'A file or folder with the same name already exists'
    case 'conflict':
      return message
    case 'permission_denied':
      return 'Cloud operation was denied (permissions or provider access)'
    case 'not_found':
      return 'Cloud file or folder was not found'
    case 'unsupported':
      return message || 'This cloud operation is not supported yet'
    case 'invalid_path':
      return message || 'Invalid cloud path'
    case 'task_failed':
      return 'Cloud operation failed. Check the Browsey logs and try again.'
    default: {
      return message
    }
  }
}

const invokeCloud = async <T>(command: string, args?: Record<string, unknown>) => {
  try {
    return await invoke<T>(command, args)
  } catch (err) {
    const normalized = normalizeError(err)
    normalized.message = userCloudErrorMessage(normalized.code, normalized.message)
    throw normalized
  }
}

export const listCloudRemotes = () =>
  invokeCloud<CloudRemote[]>('list_cloud_remotes')

export const loadCloudSetupStatus = () =>
  invoke<CloudSetupStatus>('cloud_setup_status')

export const probeCloudRemote = (remoteId: string, progressEvent?: string) =>
  invokeCloud<CloudRemoteProbeStatus>('probe_cloud_remote', { remoteId, progressEvent })

export const validateCloudRoot = (path: string) =>
  invokeCloud<CloudRootSelection>('validate_cloud_root', { path })

export const listCloudEntries = (path: string, progressEvent?: string) =>
  invokeCloud<CloudEntry[]>('list_cloud_entries', { path, progressEvent })

export const statCloudEntry = (path: string) =>
  invokeCloud<CloudEntry | null>('stat_cloud_entry', { path })

export const normalizeCloudPath = (path: string) =>
  invokeCloud<string>('normalize_cloud_path', { path })

export const createCloudFolder = (path: string, progressEvent?: string) =>
  invokeCloud<void>('create_cloud_folder', { path, progressEvent })

export const deleteCloudFile = (path: string, progressEvent?: string) =>
  invokeCloud<void>('delete_cloud_file', { path, progressEvent })

export const trashCloudEntries = (paths: string[], progressEvent?: string) =>
  invokeCloud<void>('trash_cloud_entries', { paths, progressEvent })

export const deleteCloudDirRecursive = (path: string, progressEvent?: string) =>
  invokeCloud<void>('delete_cloud_dir_recursive', { path, progressEvent })

export const deleteCloudDirEmpty = (path: string, progressEvent?: string) =>
  invokeCloud<void>('delete_cloud_dir_empty', { path, progressEvent })

export const moveCloudEntry = (src: string, dst: string, options?: CloudWriteOptions) =>
  invokeCloud<void>('move_cloud_entry', {
    src,
    dst,
    overwrite: options?.overwrite ?? false,
    prechecked: options?.prechecked ?? false,
    progressEvent: options?.progressEvent,
  })

export const renameCloudEntry = (src: string, dst: string, options?: CloudWriteOptions) =>
  invokeCloud<void>('rename_cloud_entry', {
    src,
    dst,
    overwrite: options?.overwrite ?? false,
    prechecked: options?.prechecked ?? false,
    progressEvent: options?.progressEvent,
  })

export const copyCloudEntry = (src: string, dst: string, options?: CloudWriteOptions) =>
  invokeCloud<void>('copy_cloud_entry', {
    src,
    dst,
    overwrite: options?.overwrite ?? false,
    prechecked: options?.prechecked ?? false,
    progressEvent: options?.progressEvent,
  })

export const openCloudEntry = (path: string, progressEvent?: string) =>
  invokeCloud<void>('open_cloud_entry', { path, progressEvent })

export const previewCloudConflicts = (sources: string[], destDir: string) =>
  invokeCloud<CloudConflictInfo[]>('preview_cloud_conflicts', { sources, destDir })
