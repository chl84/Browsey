# Using Browsey

[Back to README](../README.md) · [Installation](installation.md) ·
[Documentation site](https://chl84.github.io/Browsey/)

## Navigation and shortcuts

Properties disables permission and ownership edits on read-only mounts, and
shows a short explanation when mount options or the server control access.
On Linux, NTFS3 supports normal edits unless its access rules are disabled;
NTFS-3G requires confirmed `permissions`/`acl` support without `inherit`.
Unidentified `fuseblk` mounts are conservatively non-editable. NFS, SSHFS and
SMB mounts with reported Unix/POSIX or ACL support remain editable, subject to
server authorization. Browsey verifies the returned permission/ownership state;
it does not remount drives or change server policy.

On Linux, the Partitions sidebar shows total block-volume capacity in decimal
GB beside each known local volume. This is not free space. Mounts sharing the
root volume (such as Btrfs subvolumes) show capacity only at `/`; separate
partitions and USB volumes retain their own capacity labels. Unknown capacities
are hidden, including phone and network endpoints.

Right-click any partition and choose **Properties** (or use the context-menu key
or Shift+F10 while its row is focused). On Linux, **Basic** shows total, used, and
free filesystem space for mounted local volumes using the current theme. Free
space excludes filesystem reservations; a tooltip explains any reserved space.
These statistics are read when the dialog opens, without counting files.
Unmounted devices are not mounted automatically, and phone/network storage is
not probed for local usage. Ownership and permission changes still affect only
the mount root, not its contents.

Defaults are remappable in Settings:

- `Ctrl+F` search; `Ctrl+G` switch between list and grid.
- `Ctrl+A` select all; `Ctrl+C/X/V` copy, cut, and paste.
- `Ctrl+R` rename; `Ctrl+P` properties.
- `Delete` trash; `Shift+Delete` permanently delete.
- `Ctrl+H` hidden files; `Ctrl+B` bookmarks; `Ctrl+T` terminal.
- `Esc` leaves the search or filter field; pressed again, it ends the search or
  filter.

The arrow keys, `Home` and `End` select files; with `Shift` they extend the
selection. `Shift` with the left or right arrow key changes the width of a list
column while its heading has the focus.

Search starts in the current folder and includes its subfolders on local,
mounted network/mobile and cloud storage. Enter submits the query. Changing
the query clears previous results until it is submitted again. Cloud search
reads names and metadata through rclone without downloading file contents;
typing a folder filter only narrows the current folder's visible entries.
Refresh repeats a search and keeps the results on screen until the new ones are
ready. Search, Recent and Starred show the folder each item is in. Items whose
names are not valid UTF-8 cannot be shown; a notice says how many were left out.

In Settings and Properties dropdowns, arrow keys keep the highlighted option
visible. Escape closes an open dropdown and returns focus to its button;
press Escape again to close the dialog. The same behavior applies to searchable
user/group dropdowns in Properties.

Ctrl + mouse wheel zooms between list and five grid sizes (64, 96, 128, 160,
and 192 CSS pixels). Zoom is window-local and resets on restart. Grid gaps
are 8 px in Cozy and 6 px in Compact.

Column filters remain active when switching to grid view. Use **Reset** beside
**Column filters active** to clear all column filters without changing text
search, sorting, or hidden-file visibility. They end when you open another
folder.

Launch with `browsey /path/to/folder` or `browsey 'file:///path/to/folder'` to
open a particular directory. Relative paths resolve from the launch working
directory. With no argument, Settings > Start folder applies. Only one folder
per launch is supported; use `browsey -- -folder` for a relative name starting
with a dash. Invalid arguments report an error rather than silently opening Home.

On Hyprland, the titlebar retains Menu and Close but hides Minimize and
Maximize; use the compositor's controls instead. Other desktops retain the
normal buttons. Browsey does not change compositor settings.

## Drag and drop

- Drop onto a folder, breadcrumb, bookmark, mounted drive, or empty space in
  a normal directory view. Files, unmounted drives, search/virtual backgrounds,
  and views with an open dialog are not destinations.
- Hold Ctrl/Meta before starting a local drag to lock copy, or Shift to lock
  move. Ctrl/Meta wins if both are held. Otherwise internal drops use live
  modifiers and filesystem-aware defaults: move on the same filesystem,
  copy across filesystems, between servers, and between a phone and a server.
  Cloud transfers default to copy.
- Incoming drops from another app copy to the folder under the pointer.
- On Linux, drag cloud files or folders directly to another Browsey window.
  Both windows must use matching rclone configuration for the source remote,
  including the same account and root. OneDrive → Google Drive and Google Drive → OneDrive are supported.
  Incoming cloud drops always copy, including with Shift, and cannot target
  Wastebasket. Conflicts, progress and cancellation use the normal transfer UI.
- Drop onto **Wastebasket** to move items to their storage's trash. Local and
  removable volumes use system trash; Google Drive and OneDrive use provider
  trash (restore there). Network and device mounts require reported trash
  support. Unsupported drops never fall back to permanent deletion. Existing
  undo/redo behavior is retained; cloud and remote trash do not gain local undo.
  Copy-only drags started with Ctrl/Meta are rejected by Wastebasket; start a
  normal drag to trash instead. Wastebasket never opens automatically on hover.
- Hover over a destination for 850 ms to open it; drag near list/grid/sidebar
  edges to scroll. Escape cancels internal dragging.
- Copied and cut files can be pasted in other file managers, which also see
  whether they were cut. They stay on the clipboard when Browsey closes.
- Drag local files to another app without Alt. Without a start modifier,
  the receiving app chooses copy/move. Browsey does not delete sources merely
  because a drag completes. For cloud items, use **Prepare external copy…**,
  then drag the prepared button; exports are copy-only. A single selection
  cannot mix local and cloud sources.

See [native drag tests and acceptance](testing-native-drag.md) for coverage.

## Open With and archives

On Linux, choose an app in **Open With**, check **Set as default**, then press
**Open** to set the desktop handler for all files of that MIME type. Leaving
the checkbox unchecked is a one-time opening. Directories and unknown types
cannot change their defaults through this action.

Archive creation is ZIP-only, with optional AES-256 passwords. Filenames and
directory structure remain visible; readers must support WinZip AES.
Extraction supports password-protected ZIP (AES/ZipCrypto), 7z, and RAR,
including encrypted 7z/RAR headers. Batch prompts are per archive; wrong
passwords can be retried or cancelled. Passwords are not saved in settings,
history, or logs.

Extraction is not globally transactional. Completed outputs may remain after
a batch error or cancellation. Upper limits are 100 GB of extracted contents
and 2,000,000 entries; disk-space checks may stop extraction earlier.
Extracted items keep their stored modification dates. A damaged archive is
reported as an error and leaves no output behind. Symlinks and special files are
left out and counted in the message.
Private output permissions, unsupported
special files, and password-memory boundaries are described in
[archive tests and limitations](testing-archives.md).

## Cloud storage

Install rclone and configure a remote with `rclone config`, then enable
Settings > Cloud. Supported providers are OneDrive, Google Drive, and
Nextcloud (recognized Nextcloud WebDAV remotes). There is no in-app account
login. Browsey detects rclone in PATH or uses Settings > Cloud > Rclone path.
**Test connection** checks the remote's RC and CLI read paths.

Remotes appear in Network; direct navigation accepts
`rclone://REMOTE/path`. Cloud listings do not have filesystem-watch live
refresh; explicit/manual refresh is needed in some workflows.

- **New File**, **Open With**, and preflighted advanced rename are available.
  Batch rename stops at the first execution failure and reports partial
  completion; it is not transactional.
- Opening a cloud file creates a private persistent working copy, preserving
  its filename. Manage retained data in Settings > Cloud > Working copies.
  Supported newly opened files automatically save back to the same cloud object
  after a local editor save. Keep Browsey running and wait for **Cloud saves · Saved**.
  Conflicts stop saving and preserve local edits; connection failures keep a
  durable snapshot for retry. **Save as new file** remains available. Older copies
  stay manual. Native Google documents/exports and unsupported configurations
  require manual upload. See [cloud editing](cloud/cloud-editing.md) for limits
  and recovery. Copies survive restart and preview-cache clearing.
- **Compress** and **Extract** use protected local staging and the existing
  archive engine/password flow. ZIP creation uploads a new archive; extraction
  uploads a uniquely named folder. Originals always remain. Staging is removed
  after a failure or cancellation, except a finished result that could not be
  uploaded: it is kept, and the message says where. Symlinks and special files
  cannot be uploaded, also not inside a folder; compress the folder to keep its
  links. Archive/export selections must come from one cloud folder.
- **Uploading a folder** is refused before anything is sent when it holds
  links, pipes or devices, or two names the service cannot tell apart. Compress
  a folder with links and upload the archive instead.
- **Moving out of the cloud** first checks the complete copy, then puts the
  original in the trash of OneDrive or Google Drive. An original that changed in
  the meantime stays. Google documents, and folders that hold one or a shortcut to
  another folder, cannot be moved out of Google Drive; copy them instead.
- **Move to cloud trash** is available for OneDrive and Google Drive. Restore
  through the provider website; local Wastebasket does not show cloud trash.
  Nextcloud trash is not exposed. OneDrive Personal hard-delete is unsupported,
  and provider/server retention policies can retain explicitly deleted data.
- **Prepare external copy…** downloads items before copy-only export to another
  app. Cloud originals are never removed by external drag.
- **Cloud thumbs** is opt-in; currently limited to Grid view for image/pdf/svg,
  with provider and file-size guardrails.

There is no cloud undo/redo, duplicate scan, automatic sync, or atomic
conditional overwrite. Stop other writers during operations. Working copies have
no automatic retention or disk quota; remove them only after closing editors and
finishing operations. The old `cloud-open` cache is left
untouched because it may contain earlier edits.

Real-provider expansion acceptance is partial for OneDrive and pending for
Google Drive/Nextcloud, not implied by mocked tests. See the
[provider checklists](cloud/checklists/) and version-specific release notes.

For repeated cloud listing stalls, set log level to Debug and inspect
`browsey/logs/browsey.log` under the app data directory. Launching with
`BROWSEY_RCLONE_RC=0` can isolate RC-daemon vs CLI behavior. Do not automatically
repeat an ambiguous write; refresh and inspect its destination first.

## USB drives and phones

Right-click a removable USB drive for mounting, Properties, or Format. Format is
not offered for partitions on internal drives.
Formatting supports exFAT, FAT32, ext4, btrfs, and NTFS when matching system tools
are installed. Formatting erases the selected device: the dialog names its label,
model, size, device and mount point, so verify them and keep backups. Ejecting
unmounts a volume, and switches a USB drive off once nothing on it is in use.
New ext4/btrfs roots are made writable by the formatting
user; existing volumes are not automatically re-owned.

Unavailable filesystems remain visible but disabled, with the missing utility
shown below the selector. NTFS requires `mkntfs`. Reopen the dialog after
installing tools. Volume names accept ASCII letters, numbers, spaces, hyphens,
and underscores: up to 128 characters for NTFS, or 11 for the other formats.
Switching formats preserves the name but requires correcting it if it is too long.

Progress uses real UDisks percentages when available, otherwise indeterminate
progress. If completion is uncertain, inspect the device before retrying;
Browsey never automatically repeats an erase.

MTP phones are discovered through GIO and mounted on demand. Keep the phone
unlocked with USB file-transfer mode enabled. Temporary I/O errors may require
a connection check and retry. Phone Properties are informational; formatting
and POSIX permission editing are not offered. GVFS/MTP fallback moves without
verifiable output ownership may copy but refuse source deletion; inspect both
sides rather than automatically repeating the move.

Automatic refresh in GVFS/MTP folders keeps existing entries in place while
metadata and thumbnails arrive. New files are appended and deleted files are
removed; cached details remain visible while fresh metadata is pending. Use F5
or change the sort setting to apply the current sorting again. Sorting uses the
metadata currently available; a newly opened phone folder may still be resolving
dates and sizes. Background refresh does not interrupt navigation or search.

## File safety and recovery

Copies and moves keep modification dates. Moves to another filesystem also keep
your extended attributes and access lists where the destination can store them.
Under **Overwrite**, an item never replaces something the same paste created; the
later one gets a number.

Closing the window while files are being changed asks first. **Cancel tasks and
close** stops the work and lets it clean up.

Keep backups, verify paths before destructive actions, and stop other writers
during copy/move/undo. Concurrent-edit detection is not a transaction guarantee;
see the [supported boundary](audits/daily-driver/concurrent-writer-boundary.md).

Undo holds up to 50 actions for this session only, not a storage quota or
persistent history. Redo of a deletion leaves an item alone that was changed or
replaced after it was put back. Original overwrite destinations are protected with recovery
markers before being moved to backups. Failed/cancelled copies can leave
uncertain output for inspection instead of deleting another program's edits.
Blocked restoration retains backups and reports their paths. This is manual
recovery, not automatic retry or power-loss durability.

Local manual copies compare output against the written stream before accepting
completion or deleting fallback move sources. The extra target-read pass is
not a lock against later edits; GIO/cloud copy paths are different.

Moving local items to Wastebasket uses system trash without first copying the
entire contents into undo storage. Undo uses the retained trash entry while it
is available. If the system trash catalog is delayed, retry Undo after refreshing
Wastebasket. A failed or cancelled batch restores the actual trash payloads;
if an original path has become occupied, Browsey keeps the trashed data for
recovery and reports the blocked paths rather than overwriting the newer item.
This is separate from retained-backup recovery and permanent deletion below.

Settings > Stored data shows an undo-backup overview. **Show backups** lists
stored files and folders. **Recover** creates a verified copy at the original
location with progress and cancellation. If the location is occupied, missing,
unsafe or unwritable, **Recover to…** opens so you can select another local
folder and press **Recover here**. New backups record their original paths before
the original is moved or removed.
Existing files are kept; a numbered name is used on conflicts. Backups and their
protection markers remain for undo/recovery safety. A successfully verified
recovery leaves the backup list and stays hidden across Refresh and app restarts.
Failed or cancelled recoveries remain listed. Completed backups from the current Browsey instance
can be recovered without restarting. Backups being changed by a file operation
or owned by another running instance are unavailable; recover those in their
owning instance. Recovery copies the stored data, with links in a folder as
links; it does not undo an interrupted
operation or guarantee that the stored backup was originally complete.

Expand **Advanced details** for allocation, paths and retention information.
Backups are released once Undo/Redo can no longer reach them: when an action
falls outside the 50-action history, when a new action discards Redo, and when
Browsey exits normally. Permanent deletion therefore frees its space by the end
of the session at the latest. An item that cannot be kept for undo, for example
because it is on another drive and does not fit in your home folder, is not
touched until you confirm deletion without undo. A folder with another drive or
server mounted inside is refused; unmount it first. Backups of interrupted operations (recovery
markers), of a failed Undo/Redo and of a recovery still reading them are kept.
Backups left by a crash or forced quit, and those from earlier builds,
also remain: startup cleanup only removes completely empty abandoned sessions,
so recover or delete them in Settings. Older builds may delete backups on
startup, so recover needed data before downgrading. Startup logs
unchanged recovery findings at Debug; new/changed or uncertain findings produce one
combined log warning. No startup dialog or toast is shown. Diagnostic notices
do not authorize backup deletion or reconstruct undo history. Do not remove
markers merely to acknowledge a warning or free space. Cache/list maintenance,
including the cloud file cache, uses confirmation; clearing previews does not
clear persistent cloud working copies.

Right-click Wastebasket > **Empty Wastebasket…** opens a permanent-deletion
warning. Emptying cannot be undone and does not empty cloud-provider trash.
Windows network paths use permanent deletion rather than the recycle bin.

On Linux, network-mounted files (including GVFS/SFTP and phone storage) are not
downloaded into local undo backups before deletion. Browsey uses the mounted
backend's trash when supported; recovery is handled by the server/provider,
not Browsey's undo history. If trash is unavailable, a separate confirmation
is required before direct permanent deletion, even when the normal deletion
confirmation is disabled. Cancel leaves the selection unchanged; errors during
execution can leave a partially completed batch and are not automatically
retried. Stop other writers and refresh before deciding whether to retry.
Local files retain their existing undo behavior, including in mixed selections:
they are deleted first, and if one cannot be kept for undo, Browsey asks before
anything is gone.

Search/duplicate scans skip symlinks, and symlink permissions are not editable.
Extra metadata is loaded when its Properties tab opens. HDR/OpenEXR thumbnail
decoding may take longer than standard raster formats.
