# Kaiju's Dashboard — UI design system

This is the canonical **product-specific** design specification. It reconciles six
reference systems as one native Windows control deck, not six themes or a
browser UI inside a desktop application. Earlier Apple-guided rationale and
verification history are in [DESIGN_REVIEW.md](DESIGN_REVIEW.md).

The signature is a legible, accurate arrangement of the user's real screens.
Navigation and secondary actions are quieter than that map; settings must be
predictable, accessible, responsive, and reversible. Never sacrifice native
Windows behavior, real monitor geometry, or safe hardware operations for visual
similarity to a different product.

## Reference systems and how they inform Kaiju

| Reference | Adopt | Do not copy |
| --- | --- | --- |
| [Apple HIG layout](https://developer.apple.com/design/human-interface-guidelines/layout), [typography](https://developer.apple.com/design/human-interface-guidelines/typography), [accessibility](https://developer.apple.com/design/human-interface-guidelines/accessibility) | Clear hierarchy, adaptive layout, readable type, direct manipulation, focus and accessibility settings | macOS window chrome, Apple fonts, glass/translucency, or Mac-specific control conventions |
| [Atlassian spacing](https://atlassian.design/foundations/spacing/), [type scale](https://atlassian.design/foundations/typography/product-typefaces-and-scale), [applying typography](https://atlassian.design/foundations/typography/applying-typography/) | Consistent spacing, smaller related gaps and larger section gaps; semantic text roles and readable line height; 8-unit principal rhythm | Separate spacing scales or Atlassian Sans font |
| [Carbon spacing](https://www.carbondesignsystem.com/building-blocks/foundations/spacing/overview), [2x grid](https://www.carbondesignsystem.com/building-blocks/foundations/2x-grid/overview), [typography](https://www.carbondesignsystem.com/building-blocks/foundations/typography/overview), [slider accessibility](https://www.carbondesignsystem.com/building-blocks/core/components/slider/accessibility) | Consistent left edges and 16-unit internal padding; productive interface roles; labeled, keyboard-controllable, read-back sliders | IBM Plex typeface and parallel editorial/expressive layout |
| [Material structure](https://m3.material.io/foundations/designing/structure), [density](https://m3.material.io/foundations/layout/grids-spacing/density), [desktop components](https://m3.material.io/foundations/desktop/components) | Spacious target areas, 4-unit steps, consistent gaps, avoid stretching controls arbitrarily, adapt when space changes | Android chrome, animations, and Material colors |
| [Ant Grid](https://ant.design/components/grid/), [layout](https://ant.design/docs/spec/layout/), [form](https://ant.design/components/form/), [proximity](https://ant.design/docs/spec/proximity/), [font](https://ant.design/docs/spec/font/) | A flexible 24-span grid with consistent gutters; form labels and controls align and stack when insufficient room; readable fixed text roles | React components, Ant theme, or web-specific breakpoints and literal CSS widths |
| [Fluent layout](https://fluent2.microsoft.design/layout), [Fluent design tokens](https://fluent2.microsoft.design/design-tokens/), [Fluent slider](https://fluent2.microsoft.design/components/web/react/core/slider/usage/), [Windows trackbar](https://learn.microsoft.com/en-us/windows/win32/controls/trackbar-controls) | Windows-first common platform vocabulary, system typography, recognizable controls and input behavior | Replacing Win32 HWND semantics with an imitation WinUI/Fluent component library |

These are provenance links for design principles, not promises of formal
conformance with each system's full specification. Use our own semantic
palette, tokens and Win32 geometry below. Prefer primary platform
requirements over a borrowed style when they conflict.

## Spacing and sizing

All design dimensions use unscaled logical DIPs. The source of truth is
`src/design_tokens.rs`. **4 DIP is the single base unit**; 8 is two units,
a stronger visual beat for common layout. Neither the 8-DIP Atlassian/Carbon
rhythm nor Fluent/native theme values create an independent second grid.

| Role | DIP | Use |
| --- | ---: | --- |
| MICRO | 4 | Tight association, label fragments, tiny clearances |
| RELATED | 8 | Label/control or adjacent pieces of a related action |
| ROW_GAP | 12 | Standard row spacing within a group |
| PANEL_INSET / WINDOW_PAD | 16 | Card padding, primary window/content edge |
| GUTTER | 16 | Regular distributed columns; compact may use RELATED (8) |
| SECTION_GAP | 24 | Between independent groups/cards |
| LARGE | 32 | Major breathing room |
| CONTENT_MAX | 960 | Bound and center content on wide windows |

Additional multiples of 4 (e.g. 20, 40, 48, 64) are permitted for measured
component widths, insets, and larger layout gaps, not arbitrary off-grid
constants or independent systems. Distances between monitor tiles, native
physical rectangles, font advances, exact centering, measured caption sizes,
and native scrollbar/system inset dimensions are **not** spacing tokens.
They come from the user's real displays or OS APIs and must not be distorted
to snap them to the grid.

| Component metric | DIP |
| --- | ---: |
| CONTROL_MIN | 40 |
| SLIDER_MIN | 44 |
| SLIDER_COMFORT | 48 |
| CONTROL_RADIUS | 12 |
| CARD_RADIUS | 16 |
| BORDER | 1 |
| FOCUS_BORDER | 2 |

The 40-DIP token is an app-specific native-desktop component floor, not a
claim of Material conformance. Material recommends 44×44 pointer targets and
48×48 touch targets; aim for those usable hit areas when space permits, and
keep neighboring targets separated by the related gap of 8. Slider interaction
rows target 44–48 DIPs. Existing native widgets may have larger measured
minimums; text or a system-provided minimum can always grow a control. A
single-pixel optical outline and a visibly distinct focus ring remain
intentional exceptions to the spacing grid. Rounding is restrained and
secondary to control recognition and readable focus.

Scale to device pixels exactly once at the rendering/layout boundary, using
the window's current DPI. Independent Windows text scale expands font and
measured row sizes; it does not change every spacing token globally. Do not
double-apply DPI/text scale, renormalize already-scaled client widths, or
substitute a hardcoded pixel rectangle.

### Responsive grid

Use 24 flexible spans with fixed semantic gutters. This number is a layout
coordinate system for distributing content, not 24 fixed-size columns. An
8/16 label/control or 16/8 content/action split and 12/12 neighboring groups
are available when both their measured native minimums fit. At compact
window width, or when accessibility text scale makes a row too wide, stack
the same controls vertically in existing reading/tab order. At regular
width use measured columns only where useful. On Monitors, a shell of at
least 840 DIP may show paired, equal-height 12-span cards when each has
at least 400 text-scaled DIP and its heading, labels, readback and native
slider fit; otherwise stack. An unpaired final card spans the full row.
Align panels and field labels; do not stretch actions or sliders just to fill a desktop window.
At wide width, keep a centered 960-DIP content bound.

Navigation and status stay fixed; cards are inside the single clipped
scroll canvas that translates as a unit. Reflow on viewport, font or DPI
change, not every wheel message. The map should remain reachable even at
high text scale and a short viewport; dragging the map must not be necessary
for users to reach controls below it.

## Typography

Use the Windows system message font (or its platform fallback). All type
metrics in `TypeMetric` are the nominal unscaled size / line DIP, not font
rendering instructions or a clipping box.

| Role | Size / line | Weight | Purpose |
| --- | --- | --- | --- |
| TITLE | 28 / 36 | Semibold | Window content title |
| HEADING | 20 / 24 | Semibold | Group and card hierarchy |
| BODY | 16 / 24 | Regular | Control labels, buttons, descriptive content |
| META | 14 / 20 | Regular | Secondary descriptions and nonessential metadata |
| VALUE | 16 / 24 | Semibold | Numeric readbacks and concise key state |

The 14-DIP nominal secondary font is an optical exception; the line
rhythm remains on the 4-DIP grid. Important warnings, status and actionable
information should be body-sized and never relegated to barely legible
fine print. Prefer sentence case, concise labels, stable numeric readback
positions and predictable separators. Measure actual system font metrics and
caption widths, expand line boxes/rows and wrap notes; do not substitute
the line token for the measured minimum required by a particular font.
Keep existing separate DPI and Windows text-scale handling (including
high-scale content and bounded fixed chrome). Test multiline text,
long device names, mnemonics, compact windows and 225% text scale.

## Apple-inspired desktop refinement

The interface should feel thoughtfully designed like a first-party desktop settings utility: a strong editorial title, a calm desktop navigation hierarchy, rounded opaque panels with quiet boundaries, clear direct actions, and quiet functional metadata. When the client is at least 1100×560 DIP and system text is no larger than 150%, use an inset left sidebar of at least 208 DIP with original symbolic page icons and clear selected state; compact or large-text windows use a measured segmented page control, retaining icons only where they fit alongside readable labels. Navigation stays fixed and disjoint from the scroll canvas in both modes. Use Segoe UI, Windows window chrome, actual native accessibility semantics and Windows system colors for contrast themes; no borrowed Apple assets, fake titlebar controls, translucent screenshot tricks or runtime effects that hurt responsiveness. On every resize, measure the available width/height and font sizes; reflow cards, fields and navigation from the same 24-span grid rather than scale a fixed screenshot. The original single scrolling content canvas, safe display map, physical sizes, and keyboard focus remain authoritative. In ordinary themes, decorative outlines and secondary actions should not compete with the content, but interactive boundaries, focus, selected states, and high-contrast system colors remain legible and semantically distinct. The taskbar battery widget uses simple original category glyphs, semantic battery states and honest text readbacks (explicitly marked estimates where applicable), with measured multi-device widths and safe overflow behavior; Devices selection controls follow the same native control, spacing, focus, and responsive layout rules.

## Color, borders and states

The current private-label palette uses neutral porcelain and graphite surfaces with an ocean accent. Example role values (not Apple’s colors):

| Role | Light | Dark |
| --- | --- | --- |
| Canvas | #F2F3F5 | #17191D |
| Surface | #FFFFFF | #23262B |
| Control | #EBEDF0 | #2C3138 |
| Text | #20262F | #F1F3F6 |
| Secondary | #535D69 | #B8C2CD |
| Accent | #006D77 | #73D8DF |

`src/theme.rs` remains the source of truth for semantic palette roles,
Windows appearance detection and contrast theme behavior. The map maintains
its existing real-world imagery and geometry as the distinctive visual.
Avoid alternate ad hoc RGB values, duplicate palette modules, faux glass,
gradient decoration and color-only affordances. Windows contrast mode uses
the user's real system colors.

Relevant guidance: [Fluent color](https://fluent2.microsoft.design/color/),
[Fluent accessibility](https://fluent2.microsoft.design/accessibility),
[Atlassian color](https://atlassian.design/foundations/color/),
[border](https://atlassian.design/foundations/border),
[accessibility](https://atlassian.design/guidelines/product/foundations/accessibility),
[Carbon color](https://www.carbondesignsystem.com/building-blocks/foundations/color/overview)
and [Microsoft contrast themes](https://learn.microsoft.com/en-us/windows/win32/winauto/high-contrast-parameter).

Use text contrast of at least 4.5:1 for normal text, 3:1 for qualifying large
text, and at least 3:1 for necessary non-text control boundary/focus/state
information against relevant adjacent colors. Decorative dividers are not
used for information. Test light and dark role pairs, and preserve the
system contrast palette. Distinguish rest, hover, focused, pressed,
selected, disabled and pending states semantically. Focus and selection
can coexist and must both be visible. Show selection, primary-display,
unsaved/pending and error states explicitly, not just by hue. Preserve
native control semantics and keyboard interaction.

## Interaction and safety

- A slider has a clear label, enabled/unsupported state, numerical
  readback, consistent visible track and usable hit area. A restrained pill track and
  round knob may use [Fluent shapes](https://fluent2.microsoft.design/shapes/)
  with paint-only [native custom draw](https://learn.microsoft.com/en-us/windows/win32/controls/nm-customdraw-trackbar)
  while preserving the real native trackbar rectangle and accessibility. The
  track is a slim 4 DIP, the native thumb requests 40 DIP length, and the visible
  neutral raised thumb is up to 24 DIP within Windows-reported hit geometry,
  with a semantic outline and distinct focus/disabled states. The value
  stays adjacent to the track. Monitor speaker gain is distinct from system
  audio and remains a hardware monitor control; headphone battery status
  belongs in Devices. Use standard keyboard adjustment behavior, including Home/End and practical
  incremental steps, native accessibility values, and pointer/wheel
  isolation. Distinguish requested pending state from confirmed hardware
  value; confirm no unexpected writes when the user scrolls.
- Peripheral battery readings are read-only status, not sliders. Show a clear exact percentage, visibly marked voltage estimate (~% plus an explicit estimated accessible label), or explicit unavailable/disconnected/stale state, a noninteractive semantic gauge only for current known values, persistent device/category labels, and keyboard-accessible manual refresh. The optional visible taskbar battery widget must be compact and legible at native sizes; its per-device category glyphs and selected entries show only confirmed current readings or explicit unknown by shape/text. Users can choose and clear devices without changing hardware. Use verified taskbar/overflow accessibility geometry, never private shell pinning. Prefer a compact glyph + text strip; the detailed gauge remains in Devices. The standard shell notification icon must register independently of the optional separate compact strip and remain available while the user has enabled battery display and has a nonempty selection or automatic choice. Withdraw the compact strip if a verified gap is unavailable, but keep the native icon; report registration separately from actual shell visibility and placement. Never claim it is pinned or cover shell controls. See [Peripheral battery reporting](PERIPHERAL_BATTERY.md).
- Bring focused controls into view. Preserve logical Tab and Shift+Tab,
  mnemonics and popup scrolling. Do not let dragging or a clipped child
  steal unrelated page scroll. Keep viewport/header/footer stable. After the window's actual move/resize settles, coalesce to one read-only refresh of the visible page; do not refresh per drag tick, disturb staged layouts, interrupt pending hardware previews, or start scans while hidden.
- Primary display and selected display are separate states, both legible in
  the map and accessible description. Physical screen rectangles, adjacency
  and constraints must retain their true meaning. Cancel and rollback
  arrangements, modes and topology safely. Paused targets are not independent
  desktop rectangles; cloned targets share a desktop source and do not imply
  independent control routes. Each topology action names its selected physical
  target/source, exposes an honest supported or unavailable state, and uses the
  same timed Keep/Revert flow. When a topology action removes the desktop
  hosting this app, use fresh physical target/source evidence to place the
  confirmation on a surviving monitor when available. If Windows transiently
  minimizes the app during the switch, recover the confirmation at most once
  in the initial settle interval; intentional user hide/minimize, missing or
  unverified confirmation, Revert and timeout remain fail-closed. Re-read
  transient native topology results only after an explicit apply; never relax
  identity/mode checks or automatically repeat the hardware write. Keep the
  exact error visible through the automatic post-preview refresh. Never silently
  apply a preview, register test hotkeys, or make changes to real hardware in UI automation.
- Use actual Windows names and values; explicitly mark unsupported,
  unavailable, pending or failed hardware settings. Show partial success
  honestly. Keep confirmation for input changes that can disconnect control.
  Visual polish must not weaken operation guards.

## Verification

The shared tokens have pure tests for one metric lattice, component
floors and typography roles. Responsive layout tests should exercise actual
24-span width allocation and stack decisions rather than visual guesswork.
Existing native Win32 smoke tests must keep mocking display/monitor/worker
commands while creating real application HWNDs. Preserve checks for 200
rapid scroll reversals with no per-child placement churn; mouse wheel,
focus, viewport clipping/hit tests, popup scroll, resize and page selection;
status/label readability, selection/MSAA semantics, long captions and
text scaling. Exercise compact, regular and wide windows, actual DPI
changes or documented test proxies, light/dark/contrast appearance, 100%
through 225% text preference and narrow+large text together. Verify slider
keyboard/readback/scroll behavior without hardware writes.

Optional native window screenshots capture only the test application's
own mock HWND and must be labeled as mock data. Inspect them visually to
judge whitespace, readable hierarchy, alignment and component states.
Successful compilation, pure tests, and a captured mock screenshot do not
prove screen reader interoperability, physical hardware support, DDC/CI
mode changes or real multi-monitor performance. Report native Windows CI,
mock fixture scope, and any outstanding live device tests separately.
