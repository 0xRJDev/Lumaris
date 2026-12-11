# Changelog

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
