# Desktop styles

## Customizing this device

Open **Settings → Appearance → Custom styles**. Start with **Use example** or paste a JSON object. **View defaults** shows the bundled values for reference. Save only the entries you want to change so other defaults continue to follow app updates.

```json
{
  "version": 1,
  "variables": {
    "--font-size-base": "15px",
    "--tracking": "0.03em"
  },
  "light": { "--primary": "#09685b" },
  "dark": { "--primary": "#58d9bd", "--background": "#17191d" },
  "rules": {
    "button": { "letter-spacing": "var(--tracking)" },
    "[data-theme=dark] button:hover": { "text-decoration": "underline" }
  }
}
```

Only `version` is required. Use string values and CSS property names. The active `light` or `dark` map wins over `variables`, which wins over preferences and application defaults. New variables must be referenced by a style to have a visible effect. The `rules` map accepts CSS selectors and ordinary properties. Declarations are applied with important priority. Omit `!important`, comments, escapes, external resources and at-rules. CSS variables are resolved by the webview, so a missing variable reference can still make a declaration ineffective.

Preview temporarily applies changes to the desktop. Press **Esc** or leave Appearance to cancel. Save stores the JSON locally under `flock.desktop.styleOverrides.v1`, separate from regular preferences. To remove an individual override, delete its entry and save. **Reset styles** clears this configuration after confirmation and preserves other preferences.

If the interface becomes unusable, press **Ctrl+Shift+Comma** or **⌘+Shift+Comma** to pause custom styles for this session. Return to Appearance to repair or reset the saved JSON. Invalid saved JSON is ignored at startup and remains editable.

## Maintaining defaults

Edit [defaults.json](defaults.json). The Vite plugin in [styleDefaults.ts](../../styleDefaults.ts) expands the local CSS templates before Tailwind runs. The templates retain layer order, selector scopes and media queries. The unified palettes are `light` and `dark`. The system dark fallback uses the same dark palette, excluding the legacy omissions listed in `systemDarkOmit`. The preview and legacy palettes stay scoped to their original selectors.

Run the desktop build before running `e2e/01/styleOverrides.spec.ts`. The browser test serves local build assets only.
