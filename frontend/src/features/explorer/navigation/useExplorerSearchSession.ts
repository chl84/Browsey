type Mode = 'address' | 'filter'

type SearchSession = {
  submittedQuery: string
  clearedDraftQuery: string | null
}

type ExitOptions = {
  reloadOnDisable?: boolean
  skipToggle?: boolean
}

type AddressTransitionOptions = {
  path?: string
  blur?: boolean
  reloadOnDisable?: boolean
  skipToggle?: boolean
}

type Deps = {
  getCurrentPath: () => string
  getPathInput: () => string
  setPathInput: (value: string) => void
  blurPathInput: () => void
  setMode: (next: Mode) => void
  getMode: () => Mode
  isSearchSessionEnabled: () => boolean
  canUseSearch: () => boolean
  clearSearchResults: () => void
  setSearchMode: (value: boolean) => void
  setFilterValue: (value: string) => void
  toggleMode: (enabled: boolean, opts?: { reloadOnDisable?: boolean }) => Promise<void>
  goToPath: (path: string) => Promise<void>
  runSearch: (query: string) => unknown
}

export const useExplorerSearchSession = (deps: Deps) => {
  let searchSession: SearchSession = {
    submittedQuery: '',
    clearedDraftQuery: null,
  }

  const normalizeSearchQuery = (value: string) => value.trim()

  const patchSearchSession = (patch: Partial<SearchSession>) => {
    const next: SearchSession = {
      ...searchSession,
      ...patch,
    }
    if (
      next.submittedQuery === searchSession.submittedQuery &&
      next.clearedDraftQuery === searchSession.clearedDraftQuery
    ) {
      return
    }
    searchSession = next
  }

  const resetSearchSession = () => {
    patchSearchSession({
      submittedQuery: '',
      clearedDraftQuery: null,
    })
  }

  const markSearchResultsStale = (draftQuery: string) => {
    if (searchSession.clearedDraftQuery === draftQuery) return
    deps.clearSearchResults()
    deps.setFilterValue(searchSession.submittedQuery)
    patchSearchSession({ clearedDraftQuery: draftQuery })
  }

  // The input and filter change at once. Only the returned promise waits for the
  // folder to be listed again, so a late listing cannot overwrite newer input.
  const exitSearchSession = (options: ExitOptions = {}): Promise<void> => {
    const { reloadOnDisable = true, skipToggle = false } = options
    let relisted = Promise.resolve()
    if (skipToggle) {
      // The navigation that just finished has replaced any running search.
      deps.setSearchMode(false)
    } else if (deps.isSearchSessionEnabled()) {
      relisted = deps.toggleMode(false, { reloadOnDisable })
    }
    deps.setFilterValue('')
    resetSearchSession()
    return relisted
  }

  const transitionToAddressMode = async (options: AddressTransitionOptions = {}) => {
    const {
      path = deps.getCurrentPath(),
      blur = false,
      reloadOnDisable = true,
      skipToggle = false,
    } = options
    deps.setMode('address')
    const relisted = exitSearchSession({ reloadOnDisable, skipToggle })
    deps.setPathInput(path)
    if (blur) {
      deps.blurPathInput()
    }
    await relisted
  }

  const transitionToFilterMode = async (path = '') => {
    deps.setMode('filter')
    const relisted = exitSearchSession({ reloadOnDisable: false })
    deps.setPathInput(path)
    await relisted
  }

  const setSearchModeState = async (value: boolean) => {
    if (value && !deps.canUseSearch()) {
      await transitionToFilterMode('')
      return
    }
    if (!value) {
      await transitionToAddressMode({ path: deps.getCurrentPath() })
      return
    }
    deps.setPathInput('')
    resetSearchSession()
    await deps.toggleMode(true)
    deps.setMode('address')
  }

  const submitPath = () => {
    const trimmed = deps.getPathInput().trim()
    if (!trimmed) return
    void deps.goToPath(trimmed)
  }

  const submitSearch = () => {
    const currentInput = deps.getPathInput()
    patchSearchSession({
      submittedQuery: normalizeSearchQuery(currentInput),
      clearedDraftQuery: null,
    })
    void deps.runSearch(currentInput)
  }

  const enterAddressMode = async () => {
    await transitionToAddressMode({ path: deps.getCurrentPath() })
  }

  const syncSearchSessionWithInput = (
    currentInput = deps.getPathInput(),
    searchEnabled = deps.isSearchSessionEnabled(),
  ) => {
    if (!searchEnabled) {
      resetSearchSession()
      return
    }
    const draftQuery = normalizeSearchQuery(currentInput)
    const stale = draftQuery !== searchSession.submittedQuery
    if (stale) {
      markSearchResultsStale(draftQuery)
    } else {
      patchSearchSession({ clearedDraftQuery: null })
    }
  }

  const resetInputModeForNavigation = (
    returnToBreadcrumb = false,
    currentPath = deps.getCurrentPath(),
  ) => {
    void transitionToAddressMode({
      path: currentPath,
      blur: returnToBreadcrumb,
      reloadOnDisable: false,
      skipToggle: true,
    })
  }

  const isTypingFilterOrSearch = () => deps.getMode() === 'filter' || deps.isSearchSessionEnabled()

  return {
    transitionToAddressMode,
    transitionToFilterMode,
    setSearchModeState,
    submitPath,
    submitSearch,
    enterAddressMode,
    syncSearchSessionWithInput,
    resetInputModeForNavigation,
    isTypingFilterOrSearch,
  }
}
