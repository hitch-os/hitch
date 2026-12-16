Name:           hitch-os
Version:        %{_version}
Release:        %{_release}%{?dist}
Summary:        Install full, persistent Linux systems onto USB drives

License:        Apache-2.0
URL:            https://github.com/hitch-os/hitch

Requires:       gdisk
Requires:       dosfstools
Requires:       e2fsprogs
Requires:       squashfs-tools
Requires:       shadow-utils
Requires:       util-linux
Requires:       libxkbcommon
Requires:       libxkbcommon-x11
Requires:       fontconfig
Recommends:     udisks2
Recommends:     polkit
# Windows To Go (wimlib, NTFS, hivexregedit), virtual disks (qemu-img), Fedora builds (erofs). Fedora and
# openSUSE name some of them differently; this one package serves both.
Recommends:     (wimlib-utils or wimtools)
Recommends:     ntfsprogs
Recommends:     ntfs-3g
Recommends:     (perl-hivex or perl-Win-Hivex)
Recommends:     (qemu-img or qemu-tools)
Recommends:     erofs-utils
Suggests:       podman
Suggests:       efibootmgr
# Until 0.2.0 the package was called hitch, as is an unrelated TLS proxy in Fedora (1.8):
# this replaces only ours.
Obsoletes:      hitch < 0.2.0

%global debug_package %{nil}

%description
Hitch builds full, persistent Linux installations from official distro ISOs on
your own PC and writes them to one or more USB or secondary drives at once.

%install
mkdir -p %{buildroot}%{_bindir} \
         %{buildroot}%{_datadir}/applications \
         %{buildroot}%{_datadir}/icons \
         %{buildroot}%{_docdir}/%{name}
install -m 755 %{_src}/hitch-os     %{buildroot}%{_bindir}/hitch-os
install -m 755 %{_src}/hitch-build  %{buildroot}%{_bindir}/hitch-build
install -m 755 %{_src}/hitch-helper %{buildroot}%{_bindir}/hitch-helper
install -m 755 %{_src}/hitch-setup  %{buildroot}%{_bindir}/hitch-setup
install -m 644 %{_src}/share/applications/hitch-os.desktop %{buildroot}%{_datadir}/applications/hitch-os.desktop
cp -r %{_src}/share/icons/hicolor %{buildroot}%{_datadir}/icons/
install -m 644 %{_src}/LICENSE %{buildroot}%{_docdir}/%{name}/LICENSE
install -m 644 %{_src}/NOTICE  %{buildroot}%{_docdir}/%{name}/NOTICE

%files
%license %{_docdir}/%{name}/LICENSE
%doc %{_docdir}/%{name}/NOTICE
%{_bindir}/hitch-os
%{_bindir}/hitch-build
%{_bindir}/hitch-helper
%{_bindir}/hitch-setup
%{_datadir}/applications/hitch-os.desktop
%{_datadir}/icons/hicolor/*/apps/hitch-os.png
%{_datadir}/icons/hicolor/scalable/apps/hitch-os.svg
