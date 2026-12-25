/** GVFS paths are remote filesystems even though they look like local paths. */
export const isGvfsPath = (path: string | null | undefined): path is string =>
  Boolean(path && path.includes('/run/user/') && path.includes('/gvfs/'))

/** Only these paths use a backslash as separator. Elsewhere it is part of a name. */
export const isWindowsPath = (path: string) =>
  /^[A-Za-z]:(?:[\\/]|$)/.test(path) || path.startsWith('\\\\')

/** An address such as smb://nas/docs. It has no folder to list until it is connected. */
export const isServerAddress = (path: string) =>
  /^(?!rclone:|usb-volume:)[a-z][a-z0-9+.-]*:\/\//i.test(path)
