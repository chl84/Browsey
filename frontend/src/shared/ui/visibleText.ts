// Characters that draw nothing themselves, or change how the text around them is drawn: controls,
// soft hyphen, zero-width spaces, and the marks that set or override the reading direction.
// Zero-width joiners are left alone, since several scripts and emoji need them.
const HIDDEN = /\p{Cc}|[\u00AD\u061C\u180E\u200B\u200E\u200F\u2028-\u202E\u2060-\u206F\uFEFF\uFFF9-\uFFFB]/gu

const mark = (character: string) =>
  `‹U+${character.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}›`

/**
 * A name, path or message as it may be shown. A file name can hold characters that make it look
 * like another name; they are replaced by a visible mark. Use it for display only: actions need
 * the original text.
 */
export const visibleText = (text: string, { keepLineBreaks = false } = {}) =>
  text.replace(HIDDEN, (character) => (keepLineBreaks && character === '\n' ? character : mark(character)))
