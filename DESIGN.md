# Design System: iPhone Mirror — Liquid Glass

> Status: **Implemented in v1.0.0** (branch `feat/v1.0.0`).
> Scope: Linux launcher (`src/ui/launcher.rs`), macOS launcher (`launcher/*.swift`), shared pure-Rust Liquid Glass engine (`src/ui/glass.rs`), and mirror-window Toolbar & HUD (`src/ui/mirror_overlay.rs`, `src/main.rs`, `src/ui/metal_renderer.rs`).
> Optical reference: [QWEA0/Liquid-Glass-Android](https://github.com/QWEA0/Liquid-Glass-Android) — `GlassLensRenderer.kt` (lens shader), `GlassMaterial.kt` (Regular / Clear), `GlassRuntimeEffects.kt` (vibrancy, rim blender, adaptive tint).

---

## 1. Visual Theme & Atmosphere

A **dark, physical Liquid Glass** interface. Every surface behaves like a slab of thick, polished glass resting over a living backdrop: content behind it is blurred, gently **compressed toward the rim**, split into a faint spectral fringe at the very edge, and lit by a single soft light source from the upper left. Nothing is flat-white-bordered; edges catch light only where the light actually hits them.

The mood is a quiet control room at night — calm, precise, and tactile. The phone screen is always the hero; glass exists to frame it and to float controls above it without hiding it.

| Dial | Value | Meaning |
|---|---|---|
| Density | **4** — Daily App Balanced | Comfortable spacing, one primary action per view |
| Variance | **5** — Offset Asymmetric | Sidebar + stage split, asymmetric toolbar placement |
| Motion | **6** — Fluid | Spring-driven glass, press bulge, no choreography for its own sake |

Design pillars:

1. **Glass reveals, never hides.** Glass over the live phone frame must stay readable but keep the frame visible (Clear material).
2. **Light has a direction.** One global light vector drives every rim highlight in the app.
3. **One accent.** Color is reserved for state (selected, live, destructive), not decoration.
4. **Graceful degradation.** Every optical effect has a cheaper fallback and an accessibility opt-out.

---

## 2. Color Palette & Roles

All values are straight-alpha. Linux maps them to `ColorRgba::rgba(r, g, b, a)` (0–1 floats); macOS maps them to `Color(red:green:blue:).opacity()`.

### 2.1 Backdrop (behind all glass)

| Token | Value | Role |
|---|---|---|
| **Abyss Ink** | `#0E1016` | Base canvas, top-left of backdrop gradient |
| **Deep Slate** | `#141821` | Base canvas, bottom-right of backdrop gradient |
| **Tide Orb** | `#3E6FA8` @ 22% | Large soft ambient orb (upper right). Gives the lens something to refract |
| **Dusk Orb** | `#5B4E7A` @ 14% | Secondary ambient orb (lower left), desaturated violet — never neon |
| **Grain** | `#FFFFFF` @ 2.5% | 1px monochrome noise, static, baked once into the cached backdrop |

> The current backdrop (`clear_ambient_backdrop`, glow strength `0.075`) is too flat for refraction to be visible. Refraction is invisible over a flat colour or a smooth gradient — the orbs and grain exist specifically to give the lens detail to bend.

### 2.2 Glass tints

| Token | Value | Role |
|---|---|---|
| **Glass Body (Regular)** | `#FFFFFF` @ 14% over dark / `#0B0D12` @ 22% over bright | Adaptive tint — see §4.3 |
| **Glass Body (Clear)** | `#FFFFFF` @ 8% + dim `16%` | Toolbar / HUD over the live phone frame |
| **Glass Body (Chrome)** | `#1A1E27` @ 72% | Opaque fallback (high contrast, reduce transparency, low-power) |
| **Rim Light** | `#FFFFFF` @ 70% peak | Specular hairline, modulated by light direction |
| **Rim Glow** | `#FFFFFF` @ 10% peak | Inner glow on the lit side only |
| **Contact Shadow** | `#05070B` @ 30%, 16px spread, +6px y | Under floating glass. Tinted to backdrop hue, never pure black |

### 2.3 Text & icon ink

| Token | Value | Role |
|---|---|---|
| **Frost** | `#F4F6FA` @ 96% | Primary text and icons on glass |
| **Mist** | `#F4F6FA` @ 64% | Secondary text, metadata |
| **Haze** | `#F4F6FA` @ 40% | Disabled, placeholder |
| **Ink on Bright** | `#10131A` @ 92% | Auto-swapped when adaptive tint detects a bright backdrop (luminance > 0.62) |

### 2.4 State colors (single accent rule)

| Token | Value | Role |
|---|---|---|
| **Tide Blue** (the one accent) | `#74A9E8` | Selected segment, focus ring, primary CTA glass tint, progress |
| **Live Mint** | `#6CCB9A` | Status dot only: connected / streaming |
| **Signal Amber** | `#E8B66A` | Status dot only: degraded link, reconnecting |
| **Ember Red** | `#E07A7A` | Destructive CTA tint ("Stop Mirroring"), error dot |

Rules: status colors appear **only** as 6–8px dots or as a glass tint (`glassTint` absorption model, §4.4) — never as full-saturation fills. The current primary button gradients (`rgb(0.28, 0.62, 1.0)` and `rgb(0.92, 0.30, 0.34)`) are replaced by tinted glass.

---

## 3. Typography Rules

| Role | Font | Size / Weight | Notes |
|---|---|---|---|
| **Display** (stage title) | SF Pro Display → Noto Sans → DejaVu Sans | 22px / Semibold, tracking −0.2px | Hierarchy via weight and ink, not size |
| **Title** (card headers, modal title) | SF Pro Display | 15px / Semibold | |
| **Body** | SF Pro Text → Noto Sans | 13px / Regular, line-height 1.45 | Max 60ch inside cards |
| **Caption** (device subtitle, HUD detail) | SF Pro Text | 11px / Medium, tracking +0.1px | Mist ink |
| **Numeric** (bitrate, FPS, latency, transfer %) | SF Mono → JetBrains Mono → DejaVu Sans Mono | 11px / Medium, tabular | Always mono so HUD numbers do not jitter |

- Fallback chain follows the existing loader order in `src/ui/launcher.rs` (`SF-Pro-*` → Noto → DejaVu → Adwaita). **Inter is demoted** to last-resort fallback.
- Text on glass always gets a 1px soft shadow (`#05070B` @ 35%, y +0.5px) when the glass is Clear material, so it stays legible over arbitrary phone content.

---

## 4. Liquid Glass Material Model

This is the core of the system. Linux implements it in the software `Canvas` (pure Rust, no new crates); macOS implements it with SwiftUI layers (or the native `.glassEffect()` on macOS 26+).

### 4.1 Material tiers

Mapped from `GlassMaterial.kt` plus one opaque tier:

| Tier | Blur radius | Refraction | Dispersion | Tint | Dim | Used by |
|---|---|---|---|---|---|---|
| **Regular** | 18px (Linux: 1/4-res box blur ×3) | 10px | 0.10 | Adaptive (§4.3) | 0 | Sidebar, cards, settings modal, segmented selector |
| **Clear** | 6px | 8px | 0.14 | `#FFFFFF` @ 8% | 16% | Mirror Toolbar, HUD pills, toasts over the phone frame |
| **Prominent** | 18px | 12px | 0.10 | Accent / Ember via `glassTint` @ 55% | 0 | Primary CTA, active toolbar toggle |
| **Chrome** (fallback) | none | none | none | `#1A1E27` @ 72% | 0 | Reduce transparency, high contrast, battery saver, very small windows |

### 4.2 Optical pipeline (per glass surface)

Order matches the reference lens shader (`LENS_AGSL` in `GlassLensRenderer.kt`):

```text
backdrop (cached, blurred)
  -> rounded-rect SDF (existing Canvas::rounded_rect_sdf)
  -> bevel thickness profile t = clamp(-d / bevel, 0, 1)
  -> outward normal n = normalize(gradient of SDF)
  -> refraction: sample backdrop at p + n * (refractDir * slope * refractPx)
  -> dispersion: R/G/B sampled at offset * (1 - k), offset, offset * (1 + k)
  -> vibrancy saturation (non-linear, protects highlights)
  -> adaptive tint (Regular) or fixed tint + dim (Clear)
  -> glass body tint (Prominent: absorption + scatter)
  -> dual-lobe rim specular + lit-side inner glow
  -> coverage AA (1.5px feather) -> composite
```

Parameters (logical px, multiplied by `Canvas::scale`):

| Param | Regular | Clear | Prominent | Source in reference |
|---|---|---|---|---|
| `bevel` | 20 | 14 | 20 | `bevelWidth` |
| `refractPx` | 10 | 8 | 12 | `refractionHeight` |
| `refractDir` | −1 (inward, iOS-like) | −1 | −1 | `refractDir` |
| `falloff` | 2.0 (inverse-power, rim-concentrated) | 2.0 | 2.0 | `falloff` |
| `dispersion` | 0.10 | 0.14 | 0.10 | `dispersionStrength` |
| `satFactor` | 1.35 | 1.20 | 1.40 | `satFactor` |
| `specStrength` | 1.0 | 1.2 | 1.0 | `specBoost` |
| `rimBandMax` | 6 | 4 | 6 | `rimBandMax` |

Slope profile (from the reference, `falloff > 0` branch):

```text
gB    = 5^(-falloff)
slope = ((1 + 4t)^(-falloff) - gB) / (1 - gB)
```

### 4.3 Adaptive tint (Regular)

Per pixel, after blur and refraction:

```text
lum = dot(col, (0.2126, 0.7152, 0.0722))
e   = smoothstep(0.35, 0.75, lum)
col = mix(col, vec3(1 - e), 0.14 + 0.08 * e)
```

Dark backdrop → glass brightens with white @ 14%. Bright backdrop → glass darkens with ink @ 22%. Foreground ink swaps to **Ink on Bright** when the mean luminance under a surface exceeds 0.62 (sampled once per frame per surface, hysteresis ±0.05 to prevent flicker).

### 4.4 Prominent tint (colored glass)

Colored glass is modeled as an absorbing medium, not a paint fill — the backdrop detail must stay visible through the tint:

```text
absorbed  = col * mix(1, tint.rgb, 0.85)
scattered = tint.rgb * 0.38 * (1 - lum)
col       = mix(col, clamp(absorbed + scattered), tint.a)
```

### 4.5 Directional rim light

One global light vector for the whole app: **`L = normalize(-0.55, -0.83)`** (upper-left). Optional: on hover, the light leans 8° toward the cursor for the hovered surface only.

```text
facing = dot(n, -L)
lobeF  = max(facing, 0)^4.5      // lit side
lobeB  = max(-facing, 0)^4.5     // inner-wall reflection, opposite side
hair   = clamp(1 - |d + 1| / 2, 0, 1)          // 1px inside the edge, 2px half-width
glow   = inner glow from 3px inside, decaying over min(bevel*0.3, rimBandMax)
spec   = (hair * 0.70 * (lobeF + lobeB) + glow * 0.10 * lobeF) * specStrength * (1 - 0.35 * press)
```

Edges perpendicular to the light carry **no** highlight. This replaces today's uniform `stroke_rounded_rect_gradient(... white(0.36) -> white(0.14))` border.

### 4.6 Liquid press & merge

- **Press:** on mouse-down, `press` springs 0 → 1; refraction scales by `1 + 0.6 * press`, a Gaussian bulge centered on the cursor (`sigma² = 0.30 * max(halfW, halfH)²`) magnifies the content under the pointer, rim light dims 35%.
- **Merge:** adjacent toolbar buttons and the segmented selector thumb use a smooth-min SDF union (`k = 10px`) so the thumb visibly flows like mercury between segments while it animates.

---

## 5. Elevation & Layering

| Level | Surface | Material | Shadow |
|---|---|---|---|
| 0 | Ambient backdrop | — | — |
| 1 | Sidebar panel, stage panel | Regular | 16px / 28% |
| 2 | Cards, device rows (selected), segmented selector | Regular (nested: blur reuses level-1 result, no double blur) | 8px / 18% |
| 3 | Primary CTA, toolbar | Prominent / Clear | 12px / 30% |
| 4 | HUD pills, toasts | Clear | 10px / 26% |
| 5 | Settings modal + scrim (`#05070B` @ 45%) | Regular | 28px / 40% |

Rule: **no glass-on-glass-on-glass.** Nested surfaces sample the parent's already-blurred backdrop instead of re-blurring, and at most two glass levels may overlap in any pixel.

---

## 6. Component Stylings

### 6.1 Launcher (Linux + macOS)

- **Window backdrop:** §2.1 orbs + grain, rendered once per resize into a cached buffer; blurred copy cached alongside it.
- **Sidebar** (`draw_sidebar`): Regular glass, 22px corner radius, 14px inset from window edge so the backdrop shows on all sides. Header icons (bell, gear, refresh) become 32px circular Clear-glass buttons; active state uses Prominent Tide Blue tint instead of the current `rgba(0.28, 0.62, 1.0, 0.45)` fill.
- **Transport selector** (Auto / USB / Wi-Fi / AirPlay / Android): a recessed track (`#05070B` @ 25%, inner shadow 1px top) with a **liquid glass thumb** (Regular, 12px radius) that slides with spring motion and merges via smooth-min while moving.
- **Device rows:** unselected rows are not glass (plain ink on the panel, 1px `#FFFFFF` @ 6% divider). Selected row is a Regular glass pill with a 6px **Live Mint** dot. Platform chip (`HEVC` / `H.264`) uses Caption mono on a Clear capsule.
- **Primary CTA** (`draw_primary_button`): 44px tall capsule, Prominent glass — Tide Blue tint when idle ("Start Mirroring"), Ember Red tint when running ("Stop Mirroring"). Hover raises spec by 15%; press triggers liquid bulge. No outer glow.
- **Settings modal** (`draw_settings_modal`): Regular glass sheet, 26px radius, centered over a 45% scrim; toggles are capsule tracks with a glass knob (Clear) that turns Prominent Tide Blue when on.
- **Notifications stage / cards** (`draw_notifications_stage`, `NotificationsView.swift`): Regular glass cards, app icon at 28px with 7px radius, timestamp in Numeric style.
- **Update banner:** Clear glass capsule at top of stage with progress filling as a Tide Blue tinted glass segment.
- **Empty state** ("No devices found"): glass phone silhouette outline rendered with rim light only (no fill), Caption guidance below: "Connect via USB, or pair once for Wi-Fi."

### 6.2 Mirror Toolbar (new)

Today the mirror window has no on-screen controls; everything lives in keyboard shortcuts and the window title. The Toolbar makes these discoverable without covering the phone.

**Placement & shape**
- Floating **vertical capsule** docked to the right edge of the mirror window, 12px from the edge, vertically centered (asymmetric — keeps the phone's center column clean). Switches to a **horizontal capsule** at the bottom when the window is in landscape.
- Width 44px, button cell 36×36px, 6px gaps, corner radius = full capsule.
- Material: **Clear** glass sampling the live phone frame (Linux: the XRGB frame from `render_nv12_to_xrgb`; macOS: a Metal pass or `NSVisualEffectView` child — see §9).

**Buttons** (icons are 16px line glyphs, Frost ink):

| Group | Button | Action | Existing shortcut |
|---|---|---|---|
| Device | Home | `HardwareButton::Home` | `Ctrl+H` |
| Device | Back (Android) / Back gesture (iOS) | Navigate back | `Esc` |
| Device | Lock | `HardwareButton::Lock` | `Ctrl+L` |
| Device | Volume − / + | Volume buttons | `Ctrl+[` / `Ctrl+]` |
| — | divider (1px `#FFFFFF` @ 10%, 20px long) | | |
| Window | Screenshot | Save PNG | `Ctrl+S` |
| Window | Rotate | Manual rotation | `Ctrl+R` |
| Window | Mute desktop audio | Toggle | `Ctrl+M` |
| Window | Always on top | Toggle | `Ctrl+T` |
| Window | Fullscreen | Toggle | `Ctrl+Cmd+F` |

**Behavior**
- **Auto-hide:** visible on mouse move or when the pointer is within 64px of the dock edge; fades out (opacity + 6px slide toward edge) after 2.5s idle. Never hides while a toggle tooltip is open or a transfer is in progress.
- **Toggles** (Mute, Always on top) show the Prominent Tide Blue tint when active.
- **Tooltip:** Clear glass capsule to the left of the button, label + shortcut in Numeric style (e.g. `Screenshot  Ctrl+S`), 400ms hover delay.
- **Input safety:** clicks on the toolbar are consumed and never forwarded as touches to the phone; the toolbar's hit rect is excluded from the coordinate mapper.
- Optional setting: "Show mirror toolbar" (default on) in Settings.

### 6.3 Mirror HUD (new)

Transient, glanceable status that today is appended to the window title (`update_window_title`, `transfer_status`).

**HUD Pill (top-center, 16px from top edge)**
- Clear glass capsule, 32px tall, auto-width, appears for state changes then collapses to a 10px status dot after 3s.
- Content: status dot + label + optional mono detail.

| Event | Dot | Label | Detail (mono) |
|---|---|---|---|
| Connected | Live Mint | `iPhone SE · USB` / `Pixel 8 · Wireless ADB` | `HEVC 60 fps` |
| Reconnecting / media stall | Signal Amber, slow pulse | `Reconnecting…` | — |
| Rotation | — | `Landscape` / `Portrait` | — |
| Desktop audio muted | — | `Desktop audio muted` | — |
| Screenshot saved | — | `Screenshot saved` | file name |
| Error | Ember Red | short message | — |

**Transfer HUD (bottom-center)**
- Replaces the title-bar strings `"Drop {n} file(s) to send to iPhone"`, `"Sending {files} file(s)…"`, `"Sent {files} file(s) — paste on iPhone (⌘V)"`, `"Transfer failed: …"`.
- Clear glass capsule 40px tall with a progress track; progress fill is Prominent Tide Blue glass. Shows `3 / 5 files · 42%` in Numeric style.
- **Drop target:** while files hover over the window, a full-window Clear glass overlay (8% tint, 24px inset, 28px radius) with a dashed rim (rim light only, 6px dash) and centered label "Drop to send to iPhone".

**Diagnostics HUD (optional, `Ctrl+D` or Settings toggle, off by default)**
- Top-left compact Clear card, Numeric 11px: `fps 59.8 · decode 4.1 ms · bitrate 11.6 Mbps · rtt 6 ms · drops 0`. Updated at 2 Hz to avoid jitter.

The window title stays as plain `iPhone Mirror — <device>` for task switchers; status text moves into the HUD.

---

## 7. Layout Principles

- **Launcher:** two-column split — sidebar 300px fixed, stage fluid; 14px outer inset so glass floats over the backdrop on every side. Below 760px window width, the sidebar collapses into a top glass bar with the selector, device list becomes a sheet.
- **Spacing scale:** 4 / 8 / 12 / 16 / 24 / 32 px. Glass padding: 16px (cards), 12px (pills), 20px (modal).
- **Corner radii:** modal 26, panel 22, card 16, row 14, segmented thumb 12, button = capsule. Inner radius = outer radius − padding (concentric corners).
- **Mirror window:** the phone frame is never covered by more than one HUD element at a time; Toolbar and HUD pills keep a 12px minimum gap from each other.
- **Hit targets:** minimum 36×36 logical px for toolbar buttons, 44px for the primary CTA.

---

## 8. Motion & Interaction

| Interaction | Spec |
|---|---|
| Default spring | stiffness 170, damping 22 (critically damped, no overshoot on glass size) |
| Segmented thumb slide | spring stiffness 220, damping 24; SDF smooth-min merge while moving |
| Press bulge | `press` 0 → 1 in 90ms ease-out, release 1 → 0 with spring (stiffness 260, damping 18) |
| Hover | spec +15%, light vector leans ≤ 8° toward cursor, 120ms |
| Toolbar show / hide | opacity + 6px translate, 180ms in / 260ms out |
| HUD pill expand / collapse | width spring (stiffness 200, damping 24), label crossfade 120ms |
| Reconnecting dot | 1.6s opacity pulse 0.45 ↔ 1.0 — the only perpetual animation |
| Modal | scrim 160ms fade, sheet scale 0.97 → 1.0 + opacity, spring |

Rules: animate only position, scale, opacity, and shader uniforms (`press`, `touchPos`, light vector). Never re-layout text during an animation. Idle launcher must drop to **0 redraws/s** (no ambient animation loops besides the reconnecting dot).

---

## 9. Platform Implementation

### 9.1 Linux — `src/ui/launcher.rs` (software Canvas)

New `Canvas` primitives (no new crates):

| Function | Purpose |
|---|---|
| `build_backdrop_cache()` | Render orbs + grain once per resize into `backdrop`; produce `backdrop_blur` via 3-pass box blur at 1/4 resolution, bilinear upsample |
| `draw_liquid_glass(rect, radius, material: GlassMaterial, state: GlassState)` | Full §4.2 pipeline; replaces `draw_glass_surface` |
| `GlassMaterial { Regular, Clear, Prominent(ColorRgba), Chrome }` | Material tiers (§4.1) |
| `GlassState { press, touch: Option<(f32, f32)>, hover }` | Interaction uniforms |
| `sample_bilinear(buf, x, y)` | Sub-pixel sampling for refraction / dispersion |

Performance budget (1x scale, 1100×720 launcher, mid-range x86_64):

- Backdrop + blur cache rebuild: ≤ 12 ms, only on resize or theme change.
- Per-frame glass compositing: ≤ 4 ms total. Only the **bevel band** (`t < 1`) runs refraction/dispersion; the flat interior is a single blurred-backdrop lookup + tint.
- Dirty-rect redraw: only surfaces whose `GlassState` changed are recomposited.

Mirror window (Toolbar / HUD on Linux): composite onto the XRGB buffer after `render_nv12_to_xrgb`, using a 1/4-res blur of only the region under each pill (≤ 1.5 ms per frame at 1080p source).

### 9.2 macOS — `launcher/*.swift` and mirror window

- **macOS 26+:** use the native `.glassEffect(.regular)` / `.glassEffect(.clear)` with `GlassEffectContainer` for merge behavior; `.interactive()` for press feedback.
- **macOS 12–25 fallback:** `GlassSurface` becomes a layered stack: `NSVisualEffectView(.hudWindow / .popover)` → adaptive tint overlay (§4.3 approximated per surface from the window's average luminance) → **angular-gradient rim** whose bright stops sit at the light angle and its opposite (dual lobe, §4.5) → contact shadow tinted `#05070B`.
- **Mirror window Toolbar/HUD:** draw in the existing Metal path (`src/ui/metal_renderer.rs`) as an overlay pass that samples the decoded frame texture (true refraction over the phone frame), or — simpler first step — host an `NSVisualEffectView` child window with Clear-style tint.

### 9.3 Accessibility & fallbacks

| Condition | Behavior |
|---|---|
| Reduce transparency (macOS) / `IPHONE_MIRROR_GLASS=off` (Linux) | All tiers → **Chrome** |
| Increase contrast | Chrome + 1px `#FFFFFF` @ 35% uniform border, text always Frost |
| Reduce motion | Springs → 120ms opacity crossfades; no press bulge; thumb jumps |
| Window < 480px or battery saver | Refraction/dispersion disabled, blur kept |
| Text contrast | ≥ 4.5:1 for body, ≥ 3:1 for icons, measured against the tinted glass result, not the backdrop |

Config: `IPHONE_MIRROR_GLASS=full|lite|off` (default `full`); `lite` = blur + tint + rim, no refraction/dispersion.

---

## 10. Anti-Patterns (Banned)

- Uniform white borders around glass (rim light must be directional).
- Glass over flat or smooth-gradient backdrops (refraction becomes invisible — always give it detail).
- More than two stacked glass layers in any pixel; re-blurring an already blurred parent.
- Neon outer glows, purple/blue neon gradients, saturated gradient fills on buttons.
- Pure black (`#000000`) anywhere — use Abyss Ink or `#05070B`.
- Status shown only in the window title (move to HUD).
- Toolbar or HUD covering the phone's center column, or forwarding toolbar clicks as phone touches.
- Ambient perpetual animations on an idle launcher (CPU cost on a software renderer).
- Emojis in UI copy; marketing clichés ("Seamless", "Elevate", "Next-Gen").
- Inter as the primary UI font.
- Spinners for loading device lists — use glass skeleton rows with a slow shimmer along the rim only.

---

## 11. Rollout Plan

| Phase | Deliverable | Files |
|---|---|---|
| 1 | Backdrop cache + `draw_liquid_glass` (Regular / Chrome), replace `draw_glass_surface` | `src/ui/launcher.rs` |
| 2 | Prominent CTA, liquid segmented selector, press bulge, adaptive ink swap | `src/ui/launcher.rs` |
| 3 | Mirror HUD (status pill + transfer HUD + drop overlay), remove status from title | `src/main.rs`, Linux compositor path |
| 4 | Mirror Toolbar (vertical capsule, auto-hide, tooltips, hit-rect exclusion) | `src/main.rs`, `src/input/coordinate_mapper.rs` |
| 5 | macOS parity: `.glassEffect` on 26+, layered fallback on 12–25, Metal overlay | `launcher/main.swift`, `launcher/NotificationsView.swift`, `src/ui/metal_renderer.rs` |
| 6 | Settings toggles (`Show mirror toolbar`, `Glass quality`), docs + screenshots | `src/ui/launcher.rs`, `launcher/main.swift`, `README.md`, `docs/screenshots/` |

### Acceptance checklist

- [ ] Rim highlight visibly brighter on upper-left and lower-right edges, absent on the perpendicular edges.
- [ ] Backdrop orbs visibly compress into the rim of every Regular surface.
- [ ] Toolbar and HUD readable over a pure-white and a pure-dark phone screen (adaptive ink swap works).
- [ ] Idle launcher: 0 redraws/s; glass compositing ≤ 4 ms/frame on resize-free redraws.
- [ ] `IPHONE_MIRROR_GLASS=off` and macOS Reduce Transparency produce the Chrome tier everywhere.
- [ ] Clicking toolbar buttons never sends a touch to the phone.
- [ ] `cargo fmt`, `cargo clippy -D warnings`, and `cargo test` pass; new unit tests cover the slope profile, adaptive tint curve, and rim lobe math.
