# Third-Party Notices

OK Player is distributed under the **GNU General Public License, version 3 or later**
(see [`LICENSE`](LICENSE)). It links and bundles third-party components. Their notices and
licenses are reproduced or referenced below. Because OK Player links **libmpv** built with its
full (GPL) feature set, the combined work is distributed under the GPL — this is intentional and
mirrors mpv.net and IINA.

## libmpv (mpv)

- **Project:** mpv — <https://mpv.io> · <https://github.com/mpv-player/mpv>
- **Components bundled:** `libmpv-2.dll` in Windows packages, a patched
  `libmpv.so.2` in the Linux `.deb` and AppImage packages, and a source-built
  `libmpv.so` in the Flatpak beta package.
- **License:** GPL-2.0-or-later when built with GPL components (as bundled here; `libmpv-2.dll` as a
  whole is under GPL-3.0-or-later, because the FFmpeg inside it is, see below); core mpv is
  otherwise LGPL-2.1-or-later. Full text: <https://github.com/mpv-player/mpv/blob/master/LICENSE.GPL>
- **Copyright:** © the mpv developers and the MPlayer/mplayer2 projects it descends from.

The native Fedora RPM does **not** bundle libmpv or FFmpeg libraries. It
dynamically links Fedora's `mpv-libs` package and therefore uses the codec set
provided by the repositories the user has explicitly enabled. Every other lane
— Windows, the Linux `.deb`, the AppImage and the Flatpak — ships libmpv and
the FFmpeg libraries inside the artifact.

mpv in turn incorporates or links, among others, FFmpeg, libass, libplacebo,
and zlib. The dominant licenses of the bundled build are listed below; the
authoritative, per-file licensing is in each upstream project. Flatpak installs
the upstream mpv copyright and GPL/LGPL license texts in the application license
directory.

## Face models for In Focus

Only the macOS app contains the components in this section.

- **YuNet** (`rust/crates/okp-core/src/jellyfin/models/yunet_2023mar.onnx`), a face detector from
  OpenCV Zoo — <https://github.com/opencv/opencv_zoo>. **License:** MIT.
  **Copyright:** © 2020 Shiqi Yu.
- **SFace** (`face_recognition_sface_2021dec.onnx`), a face recognizer from the same project. It is
  not bundled: the player downloads it once and verifies its SHA-256. **License:** Apache-2.0.
- **tract** — <https://github.com/sonos/tract>, runs both models, together with the libraries
  listed below.

The license of YuNet:

> MIT License
>
> Copyright (c) 2020 Shiqi Yu <shiqi.yu@gmail.com>
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.

### Libraries under the MIT license

These Rust libraries come with tract. Where a library offers a choice of licenses, OK Player uses it
under the MIT license.

- anyhow 1.0.103: (no holder named; authors: David Tolnay)
- anymap3 1.1.0: Copyright © 2014–2022 Chris Morgan
- bit-set 0.11.1: Copyright (c) 2023 The Rust Project Developers
- bit-vec 0.10.2: Copyright (c) 2023 The Rust Project Developers
- chacha20 0.10.1: Copyright (c) 2019-2026 The RustCrypto Project Developers
- downcast-rs 2.0.2: Copyright (c) 2020 Ashish Myles and contributors
- dyn-clone 1.0.20: (no holder named; authors: David Tolnay)
- dyn-hash 1.0.0: (no holder named; authors: David Tolnay)
- either 1.19.0: Copyright (c) 2015 (no holder named; authors: the either contributors)
- erased-serde 0.4.12: (no holder named; authors: David Tolnay)
- filetime 0.2.30: Copyright (c) 2014 Alex Crichton
- half 2.7.1: (no holder named; authors: Kathryn Long)
- hashbrown 0.16.1: Copyright (c) 2016 Amanieu d'Antras
- inventory 0.3.27: (no holder named; authors: David Tolnay)
- itertools 0.15.0: Copyright (c) 2015 (no holder named; authors: bluss)
- lazy_static 1.5.0: Copyright (c) 2010 The Rust Project Developers
- libm 0.2.16: Copyright (c) 2018 Jorge Aparicio; Copyright © 2005-2020 Rich Felker, et al.
- lock_api 0.4.14: Copyright (c) 2016 The Rust Project Developers
- maplit 1.0.2: Copyright (c) 2015 (no holder named; authors: bluss)
- matrixmultiply 0.3.11: Copyright (c) 2016 - 2023 Ulrik Sverdrup "bluss"; Copyright (c) 2021 DutchGhost [constparse.rs]
- memmap2 0.9.12: Copyright (c) 2020 Yevhenii Reizner; Copyright (c) 2015 Dan Burkert
- metrics 0.24.6: Copyright (c) 2021 Metrics Contributors
- ndarray 0.17.2: Copyright (c) 2015 - 2021 Ulrik Sverdrup "bluss"
- nom 8.0.0: Copyright (c) 2014-2019 Geoffroy Couprie
- nom-language 0.1.0: (no holder named; authors: Geoffroy Couprie)
- num-bigint 0.4.8: Copyright (c) 2014 The Rust Project Developers
- num-complex 0.4.6: Copyright (c) 2014 The Rust Project Developers
- num-integer 0.1.47: Copyright (c) 2014 The Rust Project Developers
- num-rational 0.4.2: Copyright (c) 2014 The Rust Project Developers
- parking_lot 0.12.5: Copyright (c) 2016 The Rust Project Developers
- parking_lot_core 0.9.12: Copyright (c) 2016 The Rust Project Developers
- primal-check 0.3.4: Copyright (c) 2014 Huon Wilson
- rand 0.10.1: Copyright 2018 Developers of the Rand project; Copyright (c) 2014 The Rust Project Developers
- rand_core 0.10.1: Copyright (c) 2018-2026 The Rand Project Developers
- rand_distr 0.6.0: Copyright 2018 Developers of the Rand project
- rapidhash 4.5.1: Copyright (c) 2024 Liam Gray <gmail@liamg.me>
- rawpointer 0.2.1: Copyright (c) 2015 (no holder named; authors: bluss)
- rustfft 6.4.1: Copyright (c) 2015 The RustFFT Developers
- same-file 1.0.6: Copyright (c) 2017 Andrew Gallant
- scopeguard 1.2.0: Copyright (c) 2016-2019 Ulrik Sverdrup "bluss" and scopeguard developers
- smallvec 1.15.2: Copyright (c) 2018 The Servo Project Developers
- strength_reduce 0.2.4: Copyright (c) 2015 The RustFFT Developers
- string-interner 0.20.0: Copyright (c) 2020 by Robin Freyler
- tar 0.4.47: Copyright (c) The tar-rs Project Contributors
- tract-core 0.23.12: (no holder named; authors: Mathieu Poumeyrol)
- tract-data 0.23.12: (no holder named; authors: Mathieu Poumeyrol)
- tract-extra 0.23.12: (no holder named; authors: Mathieu Poumeyrol)
- tract-hir 0.23.12: (no holder named; authors: Mathieu Poumeyrol)
- tract-linalg 0.23.12: (no holder named; authors: Mathieu Poumeyrol)
- tract-nnef 0.23.12: (no holder named; authors: Mathieu Poumeyrol)
- tract-onnx 0.23.12: (no holder named; authors: Mathieu Poumeyrol)
- tract-onnx-opl 0.23.12: (no holder named; authors: Mathieu Poumeyrol)
- transpose 0.2.3: Copyright (c) 2022 The transpose Developers
- typeid 1.0.3: (no holder named; authors: David Tolnay)
- walkdir 3.1.1: Copyright (c) 2015 Andrew Gallant
- xattr 1.6.1: Copyright (c) 2015 Steven Allen

The mathematical part of libm comes from musl libc, whose notice adds: "Much of the math library
code (src/math/\* and src/complex/\*) is Copyright © 1993,2004 Sun Microsystems or Copyright ©
2003-2011 David Schultz or Copyright © 2003-2009 Steven G. Kargl or Copyright © 2003-2009 Bruce D.
Evans or Copyright © 2008 Stephen L. Moshier or Copyright © 2017-2018 Arm Limited and labelled as
such in comments in the individual source files. All have been licensed under extremely permissive
terms."

The MIT text, for each library above:

> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.

### foldhash

foldhash is under the zlib license:

> Copyright (c) 2024 Orson Peters
>
> This software is provided 'as-is', without any express or implied warranty. In
> no event will the authors be held liable for any damages arising from the use of
> this software.
>
> Permission is granted to anyone to use this software for any purpose, including
> commercial applications, and to alter it and redistribute it freely, subject to
> the following restrictions:
>
> 1. The origin of this software must not be misrepresented; you must not claim
>     that you wrote the original software. If you use this software in a product,
>     an acknowledgment in the product documentation would be appreciated but is
>     not required.
>
> 2. Altered source versions must be plainly marked as such, and must not be
>     misrepresented as being the original software.
>
> 3. This notice may not be removed or altered from any source distribution.

### prost

prost (0.14.6, by Dan Burkert, Lucio Franco, Casper Meijn and the Tokio contributors,
<https://github.com/tokio-rs/prost>) is under the Apache License 2.0:

> Apache License
>                         Version 2.0, January 2004
>                      http://www.apache.org/licenses/
>
> TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION
>
> 1. Definitions.
>
>    "License" shall mean the terms and conditions for use, reproduction,
>    and distribution as defined by Sections 1 through 9 of this document.
>
>    "Licensor" shall mean the copyright owner or entity authorized by
>    the copyright owner that is granting the License.
>
>    "Legal Entity" shall mean the union of the acting entity and all
>    other entities that control, are controlled by, or are under common
>    control with that entity. For the purposes of this definition,
>    "control" means (i) the power, direct or indirect, to cause the
>    direction or management of such entity, whether by contract or
>    otherwise, or (ii) ownership of fifty percent (50%) or more of the
>    outstanding shares, or (iii) beneficial ownership of such entity.
>
>    "You" (or "Your") shall mean an individual or Legal Entity
>    exercising permissions granted by this License.
>
>    "Source" form shall mean the preferred form for making modifications,
>    including but not limited to software source code, documentation
>    source, and configuration files.
>
>    "Object" form shall mean any form resulting from mechanical
>    transformation or translation of a Source form, including but
>    not limited to compiled object code, generated documentation,
>    and conversions to other media types.
>
>    "Work" shall mean the work of authorship, whether in Source or
>    Object form, made available under the License, as indicated by a
>    copyright notice that is included in or attached to the work
>    (an example is provided in the Appendix below).
>
>    "Derivative Works" shall mean any work, whether in Source or Object
>    form, that is based on (or derived from) the Work and for which the
>    editorial revisions, annotations, elaborations, or other modifications
>    represent, as a whole, an original work of authorship. For the purposes
>    of this License, Derivative Works shall not include works that remain
>    separable from, or merely link (or bind by name) to the interfaces of,
>    the Work and Derivative Works thereof.
>
>    "Contribution" shall mean any work of authorship, including
>    the original version of the Work and any modifications or additions
>    to that Work or Derivative Works thereof, that is intentionally
>    submitted to Licensor for inclusion in the Work by the copyright owner
>    or by an individual or Legal Entity authorized to submit on behalf of
>    the copyright owner. For the purposes of this definition, "submitted"
>    means any form of electronic, verbal, or written communication sent
>    to the Licensor or its representatives, including but not limited to
>    communication on electronic mailing lists, source code control systems,
>    and issue tracking systems that are managed by, or on behalf of, the
>    Licensor for the purpose of discussing and improving the Work, but
>    excluding communication that is conspicuously marked or otherwise
>    designated in writing by the copyright owner as "Not a Contribution."
>
>    "Contributor" shall mean Licensor and any individual or Legal Entity
>    on behalf of whom a Contribution has been received by Licensor and
>    subsequently incorporated within the Work.
>
> 2. Grant of Copyright License. Subject to the terms and conditions of
>    this License, each Contributor hereby grants to You a perpetual,
>    worldwide, non-exclusive, no-charge, royalty-free, irrevocable
>    copyright license to reproduce, prepare Derivative Works of,
>    publicly display, publicly perform, sublicense, and distribute the
>    Work and such Derivative Works in Source or Object form.
>
> 3. Grant of Patent License. Subject to the terms and conditions of
>    this License, each Contributor hereby grants to You a perpetual,
>    worldwide, non-exclusive, no-charge, royalty-free, irrevocable
>    (except as stated in this section) patent license to make, have made,
>    use, offer to sell, sell, import, and otherwise transfer the Work,
>    where such license applies only to those patent claims licensable
>    by such Contributor that are necessarily infringed by their
>    Contribution(s) alone or by combination of their Contribution(s)
>    with the Work to which such Contribution(s) was submitted. If You
>    institute patent litigation against any entity (including a
>    cross-claim or counterclaim in a lawsuit) alleging that the Work
>    or a Contribution incorporated within the Work constitutes direct
>    or contributory patent infringement, then any patent licenses
>    granted to You under this License for that Work shall terminate
>    as of the date such litigation is filed.
>
> 4. Redistribution. You may reproduce and distribute copies of the
>    Work or Derivative Works thereof in any medium, with or without
>    modifications, and in Source or Object form, provided that You
>    meet the following conditions:
>
>    (a) You must give any other recipients of the Work or
>        Derivative Works a copy of this License; and
>
>    (b) You must cause any modified files to carry prominent notices
>        stating that You changed the files; and
>
>    (c) You must retain, in the Source form of any Derivative Works
>        that You distribute, all copyright, patent, trademark, and
>        attribution notices from the Source form of the Work,
>        excluding those notices that do not pertain to any part of
>        the Derivative Works; and
>
>    (d) If the Work includes a "NOTICE" text file as part of its
>        distribution, then any Derivative Works that You distribute must
>        include a readable copy of the attribution notices contained
>        within such NOTICE file, excluding those notices that do not
>        pertain to any part of the Derivative Works, in at least one
>        of the following places: within a NOTICE text file distributed
>        as part of the Derivative Works; within the Source form or
>        documentation, if provided along with the Derivative Works; or,
>        within a display generated by the Derivative Works, if and
>        wherever such third-party notices normally appear. The contents
>        of the NOTICE file are for informational purposes only and
>        do not modify the License. You may add Your own attribution
>        notices within Derivative Works that You distribute, alongside
>        or as an addendum to the NOTICE text from the Work, provided
>        that such additional attribution notices cannot be construed
>        as modifying the License.
>
>    You may add Your own copyright statement to Your modifications and
>    may provide additional or different license terms and conditions
>    for use, reproduction, or distribution of Your modifications, or
>    for any such Derivative Works as a whole, provided Your use,
>    reproduction, and distribution of the Work otherwise complies with
>    the conditions stated in this License.
>
> 5. Submission of Contributions. Unless You explicitly state otherwise,
>    any Contribution intentionally submitted for inclusion in the Work
>    by You to the Licensor shall be under the terms and conditions of
>    this License, without any additional terms or conditions.
>    Notwithstanding the above, nothing herein shall supersede or modify
>    the terms of any separate license agreement you may have executed
>    with Licensor regarding such Contributions.
>
> 6. Trademarks. This License does not grant permission to use the trade
>    names, trademarks, service marks, or product names of the Licensor,
>    except as required for reasonable and customary use in describing the
>    origin of the Work and reproducing the content of the NOTICE file.
>
> 7. Disclaimer of Warranty. Unless required by applicable law or
>    agreed to in writing, Licensor provides the Work (and each
>    Contributor provides its Contributions) on an "AS IS" BASIS,
>    WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
>    implied, including, without limitation, any warranties or conditions
>    of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
>    PARTICULAR PURPOSE. You are solely responsible for determining the
>    appropriateness of using or redistributing the Work and assume any
>    risks associated with Your exercise of permissions under this License.
>
> 8. Limitation of Liability. In no event and under no legal theory,
>    whether in tort (including negligence), contract, or otherwise,
>    unless required by applicable law (such as deliberate and grossly
>    negligent acts) or agreed to in writing, shall any Contributor be
>    liable to You for damages, including any direct, indirect, special,
>    incidental, or consequential damages of any character arising as a
>    result of this License or out of the use or inability to use the
>    Work (including but not limited to damages for loss of goodwill,
>    work stoppage, computer failure or malfunction, or any and all
>    other commercial damages or losses), even if such Contributor
>    has been advised of the possibility of such damages.
>
> 9. Accepting Warranty or Additional Liability. While redistributing
>    the Work or Derivative Works thereof, You may choose to offer,
>    and charge a fee for, acceptance of support, warranty, indemnity,
>    or other liability obligations and/or rights consistent with this
>    License. However, in accepting such obligations, You may act only
>    on Your own behalf and on Your sole responsibility, not on behalf
>    of any other Contributor, and only if You agree to indemnify,
>    defend, and hold each Contributor harmless for any liability
>    incurred by, or claims asserted against, such Contributor by reason
>    of your accepting any such warranty or additional liability.
>
> END OF TERMS AND CONDITIONS
>
> APPENDIX: How to apply the Apache License to your work.
>
>    To apply the Apache License to your work, attach the following
>    boilerplate notice, with the fields enclosed by brackets "[]"
>    replaced with your own identifying information. (Don't include
>    the brackets!)  The text should be enclosed in the appropriate
>    comment syntax for the file format. We also recommend that a
>    file or class name and description of purpose be included on the
>    same "printed page" as the copyright notice for easier
>    identification within third-party archives.
>
> Copyright [yyyy] [name of copyright owner]
>
> Licensed under the Apache License, Version 2.0 (the "License");
> you may not use this file except in compliance with the License.
> You may obtain a copy of the License at
>
> 	http://www.apache.org/licenses/LICENSE-2.0
>
> Unless required by applicable law or agreed to in writing, software
> distributed under the License is distributed on an "AS IS" BASIS,
> WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
> See the License for the specific language governing permissions and
> limitations under the License.

## FFmpeg

- **Project:** FFmpeg — <https://ffmpeg.org> · <https://github.com/FFmpeg/FFmpeg>
- **Components bundled:** (1) the FFmpeg libraries inside `libmpv-2.dll`, and (2) a standalone
  `ffmpeg.exe` — a GPL `win64-gpl` build from <https://github.com/FFmpeg-Builds/FFmpeg-Builds> — used by OK
  Player for media processing (subtitle-sync audio clips; cut/convert/remux). The build is pinned in
  `scripts/fetch-ffmpeg.ps1`.
- **License:** GPL-3.0-or-later for both Windows builds: they are configured with `--enable-gpl
  --enable-version3` (FFmpeg by itself is LGPL-2.1-or-later). The GPLv3 text is the player's own
  `LICENSE.txt`. About FFmpeg's licenses: <https://www.ffmpeg.org/legal.html>
- **Copyright:** © the FFmpeg developers.

The Flatpak beta links libmpv against the GNOME/Freedesktop runtime FFmpeg
libraries. The optional `org.freedesktop.Platform.codecs-extra` extension can
replace those runtime libraries with the expanded codec build; the extension is
distributed and licensed independently by Freedesktop/Flathub.

## yt-dlp

- **Project:** yt-dlp — <https://github.com/yt-dlp/yt-dlp>
- **Component bundled:** the official `yt-dlp.exe` release binary, in the Windows packages only. OK
  Player runs it as a separate program to play YouTube links. The version is pinned in
  `scripts/fetch-yt-dlp.ps1`.
- **License:** yt-dlp itself is released under the Unlicense. The executable also contains a Python
  runtime and GPLv3+ licensed code, so the combined work is GPL-3.0-or-later. The licences of its
  components: <https://github.com/yt-dlp/yt-dlp/blob/master/THIRD_PARTY_LICENSES.txt>

## Deno

- **Project:** Deno — <https://github.com/denoland/deno>
- **Component bundled:** `deno.exe` from the official Windows release zip, in the Windows packages only.
  yt-dlp runs it as a separate program, because many YouTube videos need a JavaScript runtime. The version
  is pinned in `scripts/fetch-deno.ps1`.
- **License:** MIT. The executable also contains the V8 JavaScript engine (BSD-3-Clause,
  <https://github.com/v8/v8/blob/main/LICENSE>) and other libraries under their own licenses; the
  Deno repository's `Cargo.lock` names them.

> Copyright 2018-2026 the Deno authors
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.

## libass

- **Project:** libass — <https://github.com/libass/libass>
- **Component bundled:** the source-built subtitle renderer in the Flatpak beta.
- **License:** ISC. **Copyright:** © the libass developers.

## libplacebo

- **Project:** libplacebo — <https://github.com/haasn/libplacebo>
- **Component bundled:** the source-built rendering library in the Flatpak beta.
- **License:** LGPL-2.1-or-later. **Copyright:** © libplacebo contributors.

## zlib

- **Project:** zlib — <https://zlib.net>
- **License:** zlib license. **Copyright:** © Jean-loup Gailly and Mark Adler.

## .NET runtime, Windows App SDK / WinUI 3, CommunityToolkit.Mvvm

- **.NET runtime & libraries** — © .NET Foundation and contributors, MIT License
  (<https://github.com/dotnet/runtime>). Bundled in self-contained builds.
- **Windows App SDK / WinUI 3** — © Microsoft Corporation, MIT License
  (<https://github.com/microsoft/WindowsAppSDK>). Bundled in self-contained builds.
- **Microsoft Edge WebView2 SDK** (`Microsoft.Web.WebView2`, a dependency of the Windows App SDK) — © Microsoft
  Corporation, the BSD-style license in the package's `LICENSE.txt`
  (<https://www.nuget.org/packages/Microsoft.Web.WebView2>). Its loader and projection libraries are bundled in
  self-contained builds; the Windows shell uses them for the YouTube sign-in window. The WebView2 Runtime itself
  is a Windows component and is not bundled.
- **CommunityToolkit.Mvvm** — © .NET Foundation and contributors, MIT License
  (<https://github.com/CommunityToolkit/dotnet>).

## Chrome icon set (Lucide, plus one first-party icon)

- **Component:** the symbolic icons the Linux shell resolves for its own chrome
  (`rust/crates/okp-linux-gtk/icons/okp-*-symbolic.svg`), compiled into the
  binary as a `GResource`. The set has two origins under two licences.
- **Lucide artwork** — every icon in the set except the one named below. The
  files are renamed into an `okp-` namespace so a user's own icon theme cannot
  shadow them (see issue #731), and each 2px stroke is rendered as a filled
  outline so GTK's symbolic recolour reaches it. The transport glyphs (play,
  pause, fast-forward, skip back, skip forward), the drag handle and the
  overflow dots are rendered as solid silhouettes of the same outlines, which
  is how they read at control sizes. The shapes are upstream's.
  - **Upstream:** <https://lucide.dev> — <https://github.com/lucide-icons/lucide>
  - **Version:** Lucide 0.544.0 (`lucide-static@0.544.0`), taken from the
    design hand-off's Lucide sprite and from upstream's SVGs for the icons that
    sprite does not carry.
  - **Copyright:** as Lucide 0.544.0's licence file states it, verbatim:
    "Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2023 as
    part of Feather (MIT). All other copyright (c) for Lucide are held by
    Lucide Contributors 2025."
  - **License:** ISC, with the portions derived from Feather under MIT. Lucide
    0.544.0's licence file carries both texts, reproduced below as it has them;
    upstream does not mark per file which icons are Feather-derived, so every
    icon file names both. The ISC text:

    > Permission to use, copy, modify, and/or distribute this software for any purpose
    > with or without fee is hereby granted, provided that the above copyright notice
    > and this permission notice appear in all copies.
    > 
    > THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH
    > REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND
    > FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT,
    > INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS
    > OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER
    > TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF
    > THIS SOFTWARE.

    The MIT text, for the Feather-derived icons:

    > MIT License
    > 
    > Copyright (c) 2013-2023 Cole Bemis
    > 
    > Permission is hereby granted, free of charge, to any person obtaining a copy of
    > this software and associated documentation files (the "Software"), to deal in
    > the Software without restriction, including without limitation the rights to
    > use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
    > the Software, and to permit persons to whom the Software is furnished to do so,
    > subject to the following conditions:
    > 
    > The above copyright notice and this permission notice shall be included in all
    > copies or substantial portions of the Software.
    > 
    > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
    > IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
    > FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
    > COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
    > IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
    > CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

- **`okp-process-working-symbolic.svg` (first-party)** — the spinner predates
  the Lucide set and was left as it was: original work drawn for OK Player by
  [`scripts/generate-chrome-icons.py`](scripts/generate-chrome-icons.py).
  - **License:** GPL-3.0-or-later, the same terms as the rest of OK Player
    (see [`LICENSE`](LICENSE)).
- **Supersedes:** earlier revisions of this section described an Adwaita set
  taken under the LGPL-3 option, and before that a wholly first-party
  script-drawn set. Neither describes what ships now.
  [`LICENSE.LGPL-3.0`](LICENSE.LGPL-3.0) continues to accompany every package:
  no component in the current set is under it, but every packaging lane and
  its gate is wired to stage it, so it stays until the lanes change together.
- **Not affected:** the application icon and desktop integration
  (`rust/packaging/linux/`), which are first-party.

## Bundled Linux X11/Wayland/WebP support libraries

To run standalone on desktop Linux distributions without requiring optional X11 or media helper
packages (such as `libxpresent1`, `libxss1`, `libxv1`, `libxcb-shape0`, `libwebpmux3`,
`libwayland-cursor0`, or `libdecor-0-0`), the Linux AppImage and `.deb` packages may bundle
these permissive support libraries alongside `libmpv`:

- **X.Org client extension libraries (`libXpresent`, `libXss`, `libXv`, `libxcb-shape`)** — MIT/X11 License (<https://www.x.org>).
- **Wayland cursor library (`libwayland-cursor`)** — MIT License (<https://wayland.freedesktop.org>).
- **libdecor (`libdecor-0`)** — MIT License (<https://gitlab.freedesktop.org/libdecor/libdecor>).
- **libwebpmux** — BSD-3-Clause License (<https://chromium.googlesource.com/webm/libwebp>).

## AppImage host fallback libraries (JACK client, VA-API)

The bundled FFmpeg and libmpv link the JACK client library and the VA-API client libraries. The
host normally provides them; for hosts that do not, the Linux AppImage carries the builder's
Debian 13 copies in `usr/bin/host-fallback/`, used only when the host lacks a library:

- **JACK client library (`libjack.so.0`, JACK2)** — LGPL-2.1-or-later. **Copyright:** © the JACK
  developers. <https://jackaudio.org>, source in the Debian `jackd2` source package.
- **VA-API (`libva`, `libva-drm`, `libva-x11`, `libva-wayland`)** — MIT License. **Copyright:**
  © Intel Corporation and the libva contributors. <https://github.com/intel/libva>, source in the
  Debian `libva` source package.

## Sequoia OpenPGP

The macOS ZIP and Linux AppImage include Sequoia OpenPGP for detached
release-signature verification. Sequoia PGP contributors distribute it under
LGPL-2.0-or-later. The workspace lockfile identifies the exact version, and
the distributions include the LGPLv3 text. <https://gitlab.com/sequoia-pgp/sequoia>

## Pairing of a phone with a player

The library `okp-pairing` pairs OK Player Remote with a player. An app that contains it also contains
the Rust libraries below. OPAQUE, the protocol of the pairing, comes from
[opaque-ke](https://github.com/facebook/opaque-ke).

Under the MIT license, whose text is in [Libraries under the MIT license](#libraries-under-the-mit-license).
Where a library offers a choice of licenses, OK Player uses it under the MIT license.

- base16ct 0.2.0: Copyright (c) 2014 Steve "Sc00bz" Thomas; Copyright (c) 2022 The RustCrypto Project Developers
- base64 0.22.1: Copyright (c) 2015 Alice Maz
- block-buffer 0.10.4: Copyright (c) 2018-2019 The RustCrypto Project Developers
- cfg-if 1.0.4: Copyright (c) 2014 Alex Crichton
- const-oid 0.9.6: Copyright (c) 2020-2022 The RustCrypto Project Developers
- cpufeatures 0.2.17: Copyright (c) 2020-2025 The RustCrypto Project Developers
- crypto-bigint 0.5.5: Copyright (c) 2021 The RustCrypto Project Developers
- crypto-common 0.1.7: Copyright (c) 2021 RustCrypto Developers
- der 0.7.10: Copyright (c) 2020-2023 The RustCrypto Project Developers
- digest 0.10.7: Copyright (c) 2017 Artyom Pavlov
- elliptic-curve 0.13.8: Copyright (c) 2020-2022 RustCrypto Developers
- ff 0.13.1: Copyright (c) 2017 Sean Bowe
- generic-array 0.14.7: Copyright (c) 2015 Bartłomiej Kamiński
- getrandom 0.2.17: Copyright (c) 2018-2024 The rust-random Project Developers; Copyright (c) 2014 The Rust Project Developers
- group 0.13.0: (no holder named; authors: Sean Bowe, Jack Grigg)
- hkdf 0.12.4: Copyright (c) 2015-2018 Vlad Filippov; Copyright (c) 2018-2021 RustCrypto Developers
- hmac 0.12.1: Copyright (c) 2017 Artyom Pavlov
- libc 0.2.192: Copyright (c) The Rust Project Developers
- opaque-ke 4.0.1: (no holder named; authors: Kevin Lewi, François Garillot; © Meta Platforms, Inc. and affiliates)
- rand 0.8.8, rand_core 0.6.4: Copyright 2018 Developers of the Rand project; Copyright (c) 2014 The Rust Project Developers
- sec1 0.7.3: Copyright (c) 2021-2022 The RustCrypto Project Developers
- sha2 0.10.9: Copyright (c) 2006-2009 Graydon Hoare; Copyright (c) 2009-2013 Mozilla Foundation; Copyright (c) 2016 Artyom Pavlov
- typenum 1.20.1: Copyright (c) 2014 Paho Lurie-Gregg
- voprf 0.5.0: (no holder named; authors: Kevin Lewi; © Meta Platforms, Inc. and affiliates)
- zeroize 1.9.0: Copyright (c) 2018-2026 The RustCrypto Project Developers

Under the BSD 3-Clause license:

- curve25519-dalek 4.1.3, with the notice below.
- subtle 2.6.1: Copyright (c) 2016-2017 Isis Agora Lovecruft, Henry de Valence. All rights reserved.
  Copyright (c) 2016-2024 Isis Agora Lovecruft. All rights reserved. Its conditions and disclaimer are
  those of the first part of the notice below.

> Copyright (c) 2016-2021 isis agora lovecruft. All rights reserved.
> Copyright (c) 2016-2021 Henry de Valence. All rights reserved.
>
> Redistribution and use in source and binary forms, with or without
> modification, are permitted provided that the following conditions are
> met:
>
> 1. Redistributions of source code must retain the above copyright
> notice, this list of conditions and the following disclaimer.
>
> 2. Redistributions in binary form must reproduce the above copyright
> notice, this list of conditions and the following disclaimer in the
> documentation and/or other materials provided with the distribution.
>
> 3. Neither the name of the copyright holder nor the names of its
> contributors may be used to endorse or promote products derived from
> this software without specific prior written permission.
>
> THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
> IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
> TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
> PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
> HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
> SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
> TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
> PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
> LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
> NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
> SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
>
> ========================================================================
>
> Portions of curve25519-dalek were originally derived from Adam Langley's
> Go ed25519 implementation, found at <https://github.com/agl/ed25519/>,
> under the following licence:
>
> ========================================================================
>
> Copyright (c) 2012 The Go Authors. All rights reserved.
>
> Redistribution and use in source and binary forms, with or without
> modification, are permitted provided that the following conditions are
> met:
>
>    * Redistributions of source code must retain the above copyright
> notice, this list of conditions and the following disclaimer.
>    * Redistributions in binary form must reproduce the above
> copyright notice, this list of conditions and the following disclaimer
> in the documentation and/or other materials provided with the
> distribution.
>    * Neither the name of Google Inc. nor the names of its
> contributors may be used to endorse or promote products derived from
> this software without specific prior written permission.
>
> THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
> IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
> TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
> PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
> OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
> EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
> PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
> PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
> LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
> NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
> SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## Obtaining the source

OK Player's source is at <https://github.com/BeFeast/ok-player>. The corresponding source for the
bundled GPL components (mpv, FFmpeg) is available from the upstream projects linked above; mpv's
Windows builds and their build scripts are published at <https://github.com/zhongfly/mpv-winbuild>
and <https://sourceforge.net/projects/mpv-player-windows/>. The bundled `libmpv-2.dll` is the build pinned in
`scripts/fetch-libmpv.ps1`, of mpv at <https://github.com/mpv-player/mpv/tree/af4a2cd74959d5f734f3d772dae7362c661cf740>. The standalone `ffmpeg.exe` build
and its build scripts are at <https://github.com/FFmpeg-Builds/FFmpeg-Builds>. The bundled one is the build
`ffmpeg-n9.1-7-gb19b76de55-win64-gpl-9.1`: FFmpeg at
<https://github.com/FFmpeg/FFmpeg/tree/b19b76de5528db185d0887a931957afbb16d3194>, with the build scripts, which
name the source of every library in it, at
<https://github.com/FFmpeg-Builds/FFmpeg-Builds/tree/autobuild-2026-11-30-12-45>. The source and build scripts of
`yt-dlp.exe` are at <https://github.com/yt-dlp/yt-dlp>.
