import { derived, get, writable } from 'svelte/store'

// Open dialogs, the topmost last.
const openDialogs = writable<symbol[]>([])

export const anyModalOpen = derived(openDialogs, (dialogs) => dialogs.length > 0)

export const modalOpenState = {
  enter: (dialog: symbol) => openDialogs.update((dialogs) => [...dialogs, dialog]),
  leave: (dialog: symbol) => openDialogs.update((dialogs) => dialogs.filter((open) => open !== dialog)),
  isTopmost: (dialog: symbol) => get(openDialogs).at(-1) === dialog,
}
