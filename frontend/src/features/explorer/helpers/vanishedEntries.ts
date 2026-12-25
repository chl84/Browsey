import { getErrorCode } from '@/shared/lib/error'
import type { Entry } from '../model/types'
import { entryKind } from '../services/files.service'

// Beyond this many it is quicker to wait for the new listing.
const MAX_CHECKS = 200

/** Paths of local entries that no longer exist. Any doubt counts as existing. */
export const findVanishedEntries = async (entries: Entry[]): Promise<Set<string>> => {
  const vanished = new Set<string>()
  // The check follows links, so a link with a missing target would look vanished.
  const checkable = entries.filter(({ kind, path }) => kind !== 'link' && !path.startsWith('rclone://'))
  if (checkable.length > MAX_CHECKS) return vanished
  await Promise.all(checkable.map(async ({ path }) => {
    try {
      await entryKind(path)
    } catch (err) {
      if (getErrorCode(err) === 'not_found') vanished.add(path)
    }
  }))
  return vanished
}
