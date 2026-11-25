# Pesto UI revamp: design brief

Read `src/theme.rs` first. It is the design system; use its tokens and widgets, never raw colours.

## Why

Pesto's first UI was a generic desktop layout: dark sidebar tree, top bar of bordered buttons,
table, floating detail window. Colours are a flat grey-green, icons are emoji, every control has a
border, and the only way to move is clicking through folders. Goal: elegant, distinct, modern, and faster to
operate than a click-through tree.

## Identity: "Basil & Ink"

- Deep forest-ink canvas, depth from lightness steps (CANVAS < PANEL < SURFACE < RAISED < FLOAT),
  hairlines nearly invisible. No heavy borders; no bordered buttons at rest.
- BASIL (luminous green) means selected / yours / primary / live. Status colours (OK, WARN, DANGER,
  INFO) mean state only. VIOLET marks Helm / CRDs / extensions. Nothing else is saturated.
- Geist for text, Geist Semibold (`theme::display`) for titles, Geist Mono for data and code.
- Shapes are soft (6-12 px radii), spacing generous, rows 34 px, one primary button per view.
- Motion is tiny and purposeful (hover lift, selection glow, a slow "live" pulse). Use
  `ctx.animate_*`; never animate in a way that keeps repainting an idle window.

## Interaction model

1. **Command palette (Cmd/Ctrl+K) is the primary navigation.** Fuzzy-jump to: any page, any loaded
   resource, any namespace, any cluster context, any action (restart, scale, open logs...). The
   sidebar tree is demoted to a slim icon rail with tooltips; nothing important needs the tree.
2. **Keyboard first lists.** `/` focus filter, `j`/`k` or arrows move, `Enter` opens the inspector,
   `l` logs, `s` shell, `y` YAML, `Esc` closes. Show hints with `theme::kbd`.
3. **Row quick actions on hover**: logs, shell, YAML, delete appear on the right of the hovered row.
4. **Docked inspector** (right side panel, resizable) replaces the floating detail window. The
   list stays visible beside it; selection is a basil edge + soft glow.
5. **Status is visual**: pills for state, namespace chips with stable hue (`theme::hue_for`),
   restart counts and age as quiet mono columns, tiny CPU/mem bars where metrics exist.
6. **Cluster pulse overview**: the Overview page leads with health (nodes ready, pods by phase,
   warnings from recent events), then CPU/memory, as big calm numbers and gauges, not a table.
7. **Toasts instead of a status-bar sentence**: transient messages float bottom-right and fade;
   the bottom bar keeps only live job activity and tool state.
8. **Context bar** (replaces the top button row): cluster switcher chip with a live health dot,
   namespace selector, breadcrumb, then the palette trigger showing `Cmd K`.

## Rules

- egui 0.31 only, no new dependencies. Keep `cargo build --release` warning count from growing
  and `cargo test` green; existing behaviour (jobs, confirmations, safety prompts) must not change.
- Replace emoji icons with painted vector icons (see `icon`/`paint_*` helpers in `views.rs`; add
  a small shared icon set in `src/icons.rs` if you need more than a few).
- Check your work visually: `./target/release/pesto --demo --screenshot PATH` writes a PNG.
  Look at it, iterate. Demo mode has sample data for every page.
- Stay inside your assigned files except for the one-line hooks named in your task.
