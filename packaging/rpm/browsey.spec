# Optional manual rpmbuild spec.
# Default Browsey release packaging uses the Tauri bundler.
# See packaging/rpm/README.md for usage notes.

%global _build_id_links none
%global _missing_build_ids_terminate_build 0

Name:           browsey
Version:        1.0.9
Release:        1%{?dist}
Summary:        Minimalist and fast file explorer built with Tauri

License:        MIT
URL:            https://github.com/chl84/Browsey
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  nodejs
BuildRequires:  npm
BuildRequires:  pkgconfig(gtk+-3.0)
BuildRequires:  pkgconfig(javascriptcoregtk-4.1)
BuildRequires:  pkgconfig(libsoup-3.0)
BuildRequires:  pkgconfig(webkit2gtk-4.1)
BuildRequires:  pkgconfig(openssl)
BuildRequires:  desktop-file-utils

Requires:       gtk3
Requires:       webkit2gtk4.1
Requires:       libssl.so.3()(64bit)
Requires:       libcrypto.so.3()(64bit)

%description
Browsey is a minimalist and fast cross-platform file explorer built with a
Rust/Tauri backend and a Svelte frontend.

%prep
%setup -q -c -T
# Extract source regardless of archive top-level directory name.
tar -xf %{SOURCE0} --strip-components=1

%build
npm --prefix frontend ci
frontend/node_modules/.bin/tauri build --no-bundle -- --locked

%install
install -d %{buildroot}%{_bindir}
install -m 0755 target/release/browsey %{buildroot}%{_bindir}/browsey
install -m 0755 resources/pdfium-linux-x64/lib/libpdfium.so %{buildroot}%{_bindir}/libpdfium.so

install -d %{buildroot}%{_libdir}/Browsey
install -m 0644 THIRD_PARTY_NOTICES %{buildroot}%{_libdir}/Browsey/THIRD_PARTY_NOTICES

install -d %{buildroot}%{_datadir}/applications
install -m 0644 packaging/com.browsey.desktop %{buildroot}%{_datadir}/applications/com.browsey.desktop

install -d %{buildroot}%{_datadir}/metainfo
install -m 0644 packaging/com.browsey.metainfo.xml %{buildroot}%{_datadir}/metainfo/com.browsey.metainfo.xml

install -d %{buildroot}%{_datadir}/icons/hicolor/512x512/apps
install -m 0644 resources/icons/icon.png %{buildroot}%{_datadir}/icons/hicolor/512x512/apps/browsey.png

%files
%license LICENSE
%doc README.md
%{_bindir}/browsey
%{_bindir}/libpdfium.so
%{_libdir}/Browsey/THIRD_PARTY_NOTICES
%{_datadir}/applications/com.browsey.desktop
%{_datadir}/metainfo/com.browsey.metainfo.xml
%{_datadir}/icons/hicolor/512x512/apps/browsey.png

%changelog
* Fri Dec 25 2026 Browsey Maintainers <maintainers@example.com> - 1.0.9-1
- Release 1.0.9; see CHANGELOG.md and docs/releases/1.0.9.md

* Mon Dec 07 2026 Browsey Maintainers <maintainers@example.com> - 1.0.8-1
- Release 1.0.8; see CHANGELOG.md and docs/releases/1.0.8.md

* Sat Nov 14 2026 Browsey Maintainers <maintainers@example.com> - 1.0.7-1
- Release 1.0.7; see CHANGELOG.md and docs/releases/1.0.7.md

* Sat Oct 10 2026 Browsey Maintainers <maintainers@example.com> - 1.0.6-1
- Release 1.0.6; see CHANGELOG.md and docs/releases/1.0.6.md

* Thu Oct 08 2026 Browsey Maintainers <maintainers@example.com> - 1.0.5-1
- Release 1.0.5; see CHANGELOG.md and docs/releases/1.0.5.md

* Sat Oct 03 2026 Browsey Maintainers <maintainers@example.com> - 1.0.4-1
- Release 1.0.4; see CHANGELOG.md and docs/releases/1.0.4.md

* Wed Sep 30 2026 Browsey Maintainers <maintainers@example.com> - 1.0.3-1
- Release 1.0.3; see CHANGELOG.md and docs/releases/1.0.3.md

* Fri Sep 25 2026 Browsey Maintainers <maintainers@example.com> - 1.0.2-1
- USB formatting, MTP discovery, thumbnail scheduling, zoom, and theme polish

* Wed Mar 04 2026 Browsey Maintainers <maintainers@example.com> - 0.4.6-1
- Sync spec version with current project release

* Mon Mar 02 2026 Browsey Maintainers <maintainers@example.com> - 0.4.5-1
- Sync spec version with current project release

* Fri Feb 20 2026 Browsey Maintainers <maintainers@example.com> - 0.4.4-1
- Initial COPR spec for Browsey
