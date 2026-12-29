# Changelog

## 1.2.0 (2026-12-29)

### New

- **Dual page view:** right-click → Dual page view shows pages side by side in pairs (`0 & 1`,
  `2 & 3`, `4 & 5`, …), stepping two pages at a time
- **Tall images in the slideshow scroll down:** a tall image (at least twice as tall as wide,
  like a webtoon strip; ordinary comic pages are shown whole) is shown at 80% from its top and
  scrolled down slowly; at the bottom the slideshow waits as usual, then moves on. Up / Down
  change the speed, the wheel or a drag scrolls by hand (it goes on by itself two seconds
  later). Settings → Slideshow: shape, zoom and speed (window heights per minute), or turn it
  off.
- **Background colour to match your theme:** "Title bar" takes the title bar colour of KDE's
  colour scheme, "Custom" any colour you type (Settings → Background). Together with the
  background opacity the window can look like its title bar
- **Sharper enlarging:** zoomed-in images are enlarged with Anime4K (its largest networks),
  which removes blur and compression softness and redraws the image at twice the size with
  clean lines (about 15 ms for a comic page, once per image), instead of bicubic. Images too
  large for it (over 16 megapixels) and HDR images use AMD FSR 1 (edge-aware upscaling and
  sharpening, instant). Settings → Zoom → Enlarging: Bicubic, FSR 1 or Anime4K.
- **HDR images in HDR:** on an HDR screen, HDR photos are shown brighter than SDR white, as
  much as the screen allows: Ultra HDR JPEGs (Android phones, Google Pixel, OPPO, Samsung …),
  HEIC photos with a gain map from OPPO phones, HDR10/HLG AVIF and HEIC, JPEG XR (.jxr, Windows
  and NVIDIA HDR screenshots) and EXR/Radiance HDR. The brightness the screen can reach is read
  from KDE's display settings. Settings → Formats → Show HDR images in HDR. On SDR screens they
  are shown as before
- **JPEG XR (.jxr, .wdp, .hdp) support**

### Fixed

- The background opacity was rounded to 0, 33, 67 or 100% on GPUs that offer a 10-bit format
  first; it is now exact

## 1.1.0 (2026-12-11)

### New

- **Slideshow transitions:** slide left, right, up or down, zoom, wipe, and random (a different
  one each time) besides fade; Settings → Slideshow → Transition. They work with transparent
  images and images of different sizes
- **The window resizes smoothly** to the next image's size instead of jumping, in about a second
  (Settings → Window → Window resize time, 0 for at once); in a slideshow it moves with the
  transition
- **Space starts and stops the slideshow** (it used to switch between fit and 100%, which now has
  no key; give it one on the Keys page). A keys.conf from before moves Space over by itself
- 0 stops a running slideshow (otherwise it still shows the original size)
- Slideshows show a message when they start ("Slideshow: 3 seconds"), are cancelled or finish
- Option to show the folder in the window title: `folder/image.png` (Settings → Window → Folder
  name in the title, off)

### Fixed

- The fade between transparent images showed the old image at full strength behind the new one
  until the fade ended

## 1.0.0 (2026-12-04)

The first stable release: weeks of daily use without problems.

### New

- **Fit to screen** (S, or the right-click menu): until Lumaris closes, every image opens as
  large as the screen allows, small ones enlarged, fitted by height or width, whichever comes first

### Fixed

- SVG text without an installed font (Times New Roman, or a generic family like serif) was
  not drawn; it now uses the system's serif, sans-serif and monospace fonts

### Updated

- wgpu 30, resvg 0.50, zip 9 and libheif-rs 3

## 0.2.0 (2026-11-23)

### New

- **Keys page** in the settings (F1, replaces the key list): click a key to change it, × removes
  it, + adds one; a key that is already used offers to swap. Saved to keys.conf at once
- The **settings window pops out** of the Lumaris window like the menu (KDE Plasma and wlroots
  desktops), so a small window no longer grows for it; drag it by its header
- **Follows changes in the folder**: images added or removed by other programs appear and
  disappear (Navigation → Follow changes in the folder)
- **Hidden images** (name starting with a dot) are skipped while browsing; opening one directly
  still works (Navigation → Skip hidden images)
- **Set as wallpaper** (right-click menu; KDE Plasma and GNOME)
- Memory limit for images decoded in advance (Advanced → Memory for decoded images, 1 GB)
- More file type names in the desktop entry (BMP, ICO, TGA, PSD, camera RAW variants), so file
  managers offer Lumaris for them

### Faster

- JPEG: decoded straight to RGBA, and on all cores at once when the file has restart markers at
  the end of rows (a 119 megapixel image: 370 ms to 50 ms)
- Browsing: the image you stop on is decoded first; images skipped past are not decoded
- Images larger than the GPU allows are reduced while decoding, so showing them no longer pauses
  the window
- The opened image starts decoding before its folder is listed (faster start in large folders)
- Sorting large folders

### Fixed

- Dark fringes along transparent edges when zoomed (pixel art outlines, smooth zoom, zooming
  out): images are now held on the GPU with premultiplied alpha
- Minimum Rust version is 1.88 (1.85 was stated, but the code needed 1.88)

## 0.1.0

First release.

- GPU image viewer (wgpu: Vulkan, OpenGL fallback) for Wayland and X11, made for KDE Plasma
- Smooth zoom around the pointer, window that follows the zoom, pixel art and sharp SVG zoom
- Blurred see-through background (KWin), centred window placement (KWin script, nothing installed)
- Folder browsing in natural order, sort orders, slideshow with fades, comic archives
- Right-click menu in the desktop's style that can extend beyond the window
- Open with, open folder, copy image / path, move to trash, user commands
- Settings window, changeable keys, image info with EXIF and histogram, navigation panel
- Formats: JPEG, PNG, GIF, WebP, AVIF, HEIF, JPEG XL, SVG, camera RAW, EXR, HDR, PSD, XCF, Krita,
  OpenRaster, JPEG 2000, PDF, TIFF, BMP, QOI, ICO, TGA, PNM, DDS, farbfeld
