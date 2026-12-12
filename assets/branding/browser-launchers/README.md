---
lang: en-GB
---

# Browser launcher indicators

These SVG/ICO files combine the YouTube Router mark with a
coloured browser-initial badge. They are profile indicators, not official
Firefox, Zen, Chrome, Edge or Brave logos. The main `youtube.ico` is unchanged.

Normal builds copy these files and do not require ImageMagick. Developers who
change the source vectors can regenerate them explicitly with ImageMagick 7:

```powershell
./scripts/Build-Icon.ps1 -BrowserVariantsOnly `
  -VariantDirectory ./assets/branding/browser-launchers `
  -PreviewDirectory ./.build/icon-previews/browser-indicators
```

The editable badge sources are in `../browser-badges`. The shared mark is
in `../07d-rounded/a.svg`. Each ICO includes 16, 24, 32, 48, 64, 128 and
256 px frames. SVGs declare `xml:lang="en-GB"` explicitly.

Review the generated contact sheet before staging changed artwork. Browser
launcher badges do not modify the running browser window's icon or grouping.
