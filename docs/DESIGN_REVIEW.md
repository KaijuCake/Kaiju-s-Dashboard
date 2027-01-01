# Kaiju's Dashboard — design direction

Historical v0.1.2 design review; the canonical current design tokens and refinements live in [UI_DESIGN_SYSTEM.md](UI_DESIGN_SYSTEM.md).

Design pass based on [apple-design-skill](https://github.com/dickwu/apple-design-skill), reference revision `1a49b2289d23e34be196334786c8d176827586a5`. This is an original Windows desktop utility, not an Apple application; we apply cross-platform principles and translate system behavior to native Win32. No Apple artwork, fonts, chrome, or web imitation is incorporated.

## Review of the preceding build

**Purpose.** Give a multi-monitor PC user a quick, trustworthy control deck for screen arrangements, monitor hardware settings, and Windows playback outputs. The characteristic visual should be the diagram of their real physical display setup.

- **Accessibility / high:** The initial design reused one OS-derived message font without a distinct heading/body hierarchy or text-size-aware row spacing. Some low-contrast borders provided insufficient control separation. Improve legibility, focus indication, semantic colors, and adaptive control sizing. References: [Accessibility — Vision and Mobility](https://developer.apple.com/design/human-interface-guidelines/accessibility), [Typography — Ensuring legibility](https://developer.apple.com/design/human-interface-guidelines/typography), [Color — Inclusive color](https://developer.apple.com/design/human-interface-guidelines/color).
- **Hierarchy / high:** All headings shared the accent, repeated ordinal labels implied steps where none existed, and many actions competed equally. Keep a single dominant map and clear primary actions; distinguish navigation, content headings, device information, and status. References: [Layout — Visual hierarchy](https://developer.apple.com/design/human-interface-guidelines/layout), [Buttons — Style](https://developer.apple.com/design/human-interface-guidelines/buttons).
- **Craft / medium:** Retain native window controls, genuine proportional display diagram, immediate feedback, reversible previews, and tested one-panel scrolling. Remove ornamental numbering and duplicate decoration; make the useful content the identity, with a restrained display-inspired accent. References: [Design principles](https://developer.apple.com/design/human-interface-guidelines/design-principles), [Designing for macOS](https://developer.apple.com/design/human-interface-guidelines/designing-for-macos) (desktop concepts, not Mac-specific conventions).

## Direction: calibrated display deck

The setup map is the signature: it reflects the actual connected displays, identifies the primary display and selection explicitly, and communicates drag constraints. Everything around it is quiet and clearly actionable.

Compact layout: the native title and navigation stay fixed; cards stack in an independently clipped scrolling content area, with an always-visible status area. Regular layout: comfortable consistent spacing and alignment around the map and grouped actions, rather than arbitrarily stretched controls. The same controls are available in both. Verify keyboard focus, tab navigation, popup scrolling and resize at supported widths.

```text
+-----------------------------+
| Kaiju's Dashboard   Refresh |
| Displays | Monitors | Audio |
+-----------------------------+
| Desk map                    |
|      [1] [2 PRIMARY] [3]    |
| Preview / Reset / Settings  |
| Saved layouts               |
| Display modes & shortcuts   |
+-----------------------------+
| Ready / safe preview status |
+-----------------------------+
```

Regular-width layout follows the same reading order but centers a bounded content column; the map gets more room without stretching individual controls into giant hit targets.

```text
+------------------------------------------------+
| Kaiju's Dashboard                      Refresh |
|          Displays     Monitors     Audio       |
+------------------------------------------------+
|   +----------------------------------------+   |
|   | Desk map                            2  |   |
|   |   [Portrait] [Primary landscape] [3]   |   |
|   |   selected display • dimensions       |   |
|   | Preview arrangement     Reset Settings|   |
|   +----------------------------------------+   |
|   | Saved arrangements / display modes    |   |
|   +----------------------------------------+   |
+------------------------------------------------+
| Ready                                          |
+------------------------------------------------+
```

Style choices are product-specific and measured, not claimed as Apple-provided hex values. Neutral system-aware surfaces leave the map and actionable state as the focus; system typography and accessible contrast carry hierarchy. Navigation uses native Windows page controls with a clearly selected state, rather than attempting to reproduce macOS tab semantics. Native Windows behavior, direct manipulation, keyboard access and reversible previews take priority over copying another operating system's appearance. No animated scroll easing or runtime transparency effects were introduced.

## Semantic appearance tokens

The proposed palette is original, with role-based light/dark values (CSS RGB form shown for readability). The app uses opaque native color fills and observes Windows appearance; a Windows contrast theme uses the actual system window/text/highlight color pairs.

| Role | Light | Dark |
| --- | --- | --- |
| Canvas | #EEF3F5 | #101923 |
| Card surface | #FFFFFF | #1B2833 |
| Primary text | #172B35 | #F0F5F7 |
| Secondary text | #465D69 | #A6B9C3 |
| Action | #006B68 | #63DDD2 |
| Caution | #895300 | #F1BE77 |

Independent WCAG sRGB contrast computation: primary text vs card 14.65:1 light / 13.67:1 dark; secondary 6.93:1 / 7.40:1; action label vs fill 6.36:1 / 9.77:1; control outline vs pressed fill 3.34:1 / 3.04:1. Selected map detail pairs measured 5.75:1 / 4.77:1. The named role table and contrast regression tests are in `src/theme.rs` and `tests/theme.rs`; these are computed product choices, not Apple's actual system color values. Color alone never indicates selection or primary status.

The Windows text-scale preference is a separate accessibility input from DPI. Content rows grow and wide action pairs stack as needed; the fixed header is deliberately bounded to preserve a navigable viewport. The extreme sizes need real Windows accessibility testing; a synthetic DPI resize alone does not establish screen-reader or independent text-size support.

## Verification

The prerequisite scrolling patch passed native Win32 tests on a mock monitor setup: 200 rapid reversals, 200 content translations, zero placement/show/size messages on the watched child, and two paints. The new visual pass must repeat that test and verify layout, theme and control behavior with mock devices. Physical monitor, vendor-specific DDC/CI, and live multi-monitor visual checks still require the owner's PC.
