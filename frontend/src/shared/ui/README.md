# Shared UI controls

Reuse these components in feature views and dialogs instead of styling native
controls separately:

- `Checkbox`: bind `checked`, or pass `checked` and handle `change`. Use the
  default slot for the label and the `description` slot for supporting text.
- `Radio`: pass a common, unique `name` for each group, a `value`, and a
  controlled `checked` state. Update the owning state in `on:change`. Native
  inputs retain mutual exclusion, form semantics, and arrow-key navigation.
- `TextField`: use for text, search, and password inputs. Bind `element` instead
  of `this` when the caller needs access to the input. Password visibility must
  only change `type`, not the field's styling or dimensions.
- `Slider` and `ComboBox`: use for ranges and custom option selectors.
  For an action selector, use `resetOnSelect` and a descriptive `ariaLabel`;
  choices dispatch `change` without replacing the action placeholder. Options
  may set `disabled`, which blocks pointer selection and is skipped by arrow keys.
  Use `fixedDropdown` inside scrollable lists so choices escape overflow clipping.
  Give a `ComboBox` with a visible label that label's id in `ariaLabelledby`; its
  value is read after it. Label a `Slider` or text field with `<label for>`.
- `ModalShell`: use for shared modal layout, focus handling, and action slots.
  Nested overlays render beside the parent dialog's scroll surface so native
  scrollbar layers stay behind them; component ownership and cleanup are retained.
  Escape and Tab belong to the topmost dialog, also when it refuses to close
  (`closeOnEscape={false}`) or the focus has fallen back to the page.
- `ProgressBar`: use for progress, or set `role="meter"` for measured values
  such as disk usage. Supply a descriptive `label`/`valueText`; `fillColor` may
  reference a theme token without changing the styling of other bars.
- `visibleText`: pass every file name, path or message through it where it is
  shown. It replaces characters that are invisible or change the reading direction
  by a mark such as `‹U+202E›`, so that one name cannot pass for another. Actions
  use the original text. `Toast`, `Notice`, `ConfirmActionModal`, `ConflictModal`
  and `tooltip` already do this.
- `tooltip`: set `focusOwner` to the selector of the control around a label, such as
  a file row, to show the tooltip on that control's keyboard focus too.

Use the existing theme and density variables from `app.css`. Checkbox and radio
indicators intentionally share size, foreground, border, disabled, and focus
tokens; radios remain circular to distinguish single-choice groups.

Use `modal-scroll` on inner modal scroll surfaces. It reserves a stable scrollbar
gutter and leaves end padding for overlay scrollbars and keyboard focus rings,
using the current scrollbar width and density. Set `--modal-scroll-gap` only when
the surface needs a different gap. Keep local padding on the other sides so it
does not override the shared end padding.

Modal buttons use shared global styles: `secondary` for cancellation and
secondary actions, `primary` for highlighted non-destructive actions, and
`danger` for destructive actions such as overwrite, delete, and format. A dialog
for something that cannot be undone starts on Cancel.

Buttons and elements with `role="button"` inherit the global `:focus-visible`
ring. Do not remove it unless an equally visible keyboard-focus treatment
replaces it. Controls revealed on hover must also be visible on keyboard focus.
Inside a scrolling list, draw the ring inside the item with a negative
`outline-offset`, or the list clips it.

Errors in a dialog have `role="alert"`, and the field they are about points to them
with `aria-describedby`.
