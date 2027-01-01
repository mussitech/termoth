# Third-Party Notices

Termoth builds upon the following open-source projects and typefaces. All respective copyrights and license terms remain with their original authors.

## `libghostty-vt`

- **License:** MIT License
- **Upstream:** <https://github.com/ghostty-org/ghostty>
- **Role in Termoth:** Core VT terminal emulation engine integrated through `termoth-vt-sys` and `termoth-vt`.

## `Figtree`

- **License:** SIL Open Font License 1.1 (OFL-1.1) — full text in [`assets/fonts/figtree/OFL.txt`](./assets/fonts/figtree/OFL.txt)
- **Version:** `v2.0.3` (bundled static TTF weights: Regular, Medium, SemiBold, Bold)
- **Upstream:** <https://github.com/erikdkennedy/figtree>
- **Role in Termoth:** Primary UI sans-serif typeface for chrome, tabs, sidebar, dialogs, and status text.

## `JetBrains Mono`

- **License:** SIL Open Font License 1.1 (OFL-1.1) — full text in [`assets/fonts/jetbrains-mono/OFL.txt`](./assets/fonts/jetbrains-mono/OFL.txt)
- **Version:** `v2.304` (bundled static TTF weights: Regular, Medium, SemiBold, Bold)
- **Upstream:** <https://github.com/JetBrains/JetBrainsMono>
- **Role in Termoth:** Monospace typeface for the terminal grid, keyboard shortcuts, hashes, timestamps, and tabular metrics.

## `Symbols Nerd Font Mono` (`NerdFontsSymbolsOnly`)

- **License:** MIT License — full text in [`assets/fonts/nerd-symbols/LICENSE`](./assets/fonts/nerd-symbols/LICENSE). Redistributed unmodified.
- **Also includes:** icon glyphs under MIT, Apache-2.0, SIL OFL-1.1, The Unlicense and Creative Commons Attribution 4.0 (creativecommons.org/licenses/by/4.0), among them Microsoft Codicons and Font Awesome Free (CC BY 4.0).
- **Version:** `v3.5.1` (bundled static TTF: `SymbolsNerdFontMono-Regular.ttf`)
- **Upstream:** <https://github.com/ryanoasis/nerd-fonts> (upstream license & attribution notices maintained in the Nerd Fonts repository and `assets/fonts/nerd-symbols/LICENSE`)
- **Upstream Icon-Set Attributions:**
  - **Microsoft Codicons** (`0.0.45`, <https://github.com/microsoft/vscode-codicons>) — CC BY 4.0 (<https://creativecommons.org/licenses/by/4.0/>)
  - **Font Awesome Free** (`6.5.1`, <https://github.com/FortAwesome/Font-Awesome>) — CC BY 4.0 (<https://creativecommons.org/licenses/by/4.0/>)
  - **Material Design Icons** (<https://github.com/Templarian/MaterialDesign-Font>) — Apache License 2.0
  - **Pomicons** (`1.001`, <https://github.com/gabrielelana/pomicons>) and **Weather Icons** (`2.0.10`, <https://github.com/erikflowers/weather-icons>) — SIL Open Font License 1.1
  - **Devicons** (`2.17.0`), **GitHub Octicons** (`18.3.0`), **Seti UI**, **Powerline Symbols**, **Powerline Extra Symbols**, **Font Awesome Extension**, **Hack Extra Glyphs**, and **IEC Power Symbols** — MIT License
  - **Font Logos** (`1.3.0`, <https://github.com/lukas-w/font-logos>) — The Unlicense
- **Role in Termoth:** Monospace Nerd Font symbol fallback typeface for terminal prompt glyphs, git indicators, and CLI icons.

## `gpui`

- **License:** Apache License 2.0
- **Upstream:** <https://github.com/zed-industries/zed>
- **Role in Termoth:** Cross-platform GPU-accelerated UI rendering framework.

## `portable-pty`

- **License:** MIT License
- **Upstream:** <https://github.com/wezterm/wezterm>
- **Role in Termoth:** Cross-platform pseudoterminal (PTY) abstraction.

## `Microsoft.Windows.Console.ConPTY`

- **License:** MIT License
- **Version:** `1.25.261218001` (pinned NuGet package verified by SHA-256 via `cargo xtask stage-conpty`)
- **Upstream:** <https://github.com/microsoft/terminal>
- **Role in Termoth:** Windows ConPTY pseudoconsole host support (`conpty.dll` and matching `OpenConsole.exe`, staged unmodified preserving Microsoft Authenticode signatures).

## `option-ext`

- **License:** Mozilla Public License 2.0 (MPL-2.0) — unmodified upstream crate; source available at the upstream repository
- **Version:** `0.2.0`
- **Upstream:** <https://github.com/soc/option-ext>
- **Role in Termoth:** Transitive `Option` helper pulled by `dirs-sys` <- `dirs` <- `zed-font-kit` (`gpui_platform`).

## `dwrote`

- **License:** Mozilla Public License 2.0 (MPL-2.0) — unmodified upstream crate; source available at the upstream repository
- **Version:** `0.11.5`
- **Upstream:** <https://github.com/servo/dwrote-rs>
- **Role in Termoth:** Transitive Windows DirectWrite bindings pulled by `zed-font-kit` (`gpui_platform`).

---

For the complete dependency license graph of Rust crates in the workspace, refer to `Cargo.lock` and `deny.toml`.
