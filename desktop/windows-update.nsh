; /UPDATE skips the old uninstaller. Only touch ordinary files and directories.
; Missing paths return -1, which also fails the directory/reparse-point mask.
!macro _OpenRoomPath kind path yes no
  System::Call 'kernel32::GetFileAttributesW(w "${path}") i .r0'
  IntOp $0 $0 & 0x410
  IntCmp $0 ${kind} "${yes}" "${no}" "${no}"
!macroend
!define PlainDir "0x10 OpenRoomPath"
!define PlainFile "0 OpenRoomPath"

; Expand the fixed 0.7.35–0.7.38 package inventory at compile time.
; shortcut: paths identify shipped files, add hashes if in-place edits must survive.
!macro RetireFiles names
  !searchparse "${names}" "" retiredName "|" retiredRest
  ${If} ${PlainFile} "$1\${retiredName}"
    Delete "$1\${retiredName}"
  ${EndIf}
  !if "${retiredRest}" != ""
    !insertmacro RetireFiles "${retiredRest}"
  !endif
!macroend
!define Retire "!insertmacro RetireFiles"

!macro NSIS_HOOK_POSTINSTALL
  ${If} $OldMainBinaryName == "advanced-explorer-desktop.exe"
  ${OrIf} $OldMainBinaryName == "openroom-desktop.exe"
    Push $0
    Push $1
    ${If} ${PlainDir} "$INSTDIR"
      ${If} ${PlainDir} "$INSTDIR\ai-denoise"
      ${AndIf} ${PlainFile} "$INSTDIR\msvcp140.dll"
      ${AndIf} ${PlainFile} "$INSTDIR\msvcp140_1.dll"
      ${AndIf} ${PlainFile} "$INSTDIR\vcruntime140.dll"
      ${AndIf} ${PlainFile} "$INSTDIR\vcruntime140_1.dll"
        StrCpy $1 "$INSTDIR\ai-denoise"
        ${Retire} "model_bayer.onnx|onnxruntime.dll|DirectML.dll|"
        ${Retire} "msvcp140.dll|msvcp140_1.dll|vcruntime140.dll|vcruntime140_1.dll|"
        RMDir "$1"
      ${EndIf}

      ${If} ${PlainFile} "$INSTDIR\camera.zip"
      ${AndIf} ${PlainFile} "$INSTDIR\openroom_rtengine.dll"
      ${AndIf} ${PlainDir} "$INSTDIR\rtengine"
      ${AndIf} ${PlainFile} "$INSTDIR\rtengine\camconst.json"
        StrCpy $1 "$INSTDIR"
        ${Retire} "libINIReader-0.dll|libLerc.dll|libbrotlicommon.dll|libbrotlidec.dll|libcrypto-4-x64.dll|"
        ${Retire} "libcurl-4.dll|libdeflate.dll|libexiv2-28.dll|libexpat-1.dll|libffi-8.dll|libfftw3f-3.dll|"
        ${Retire} "libfftw3f_omp-3.dll|libgcc_s_seh-1.dll|libgio-2.0-0.dll|libgiomm-2.4-1.dll|libglib-2.0-0.dll|"
        ${Retire} "libglibmm-2.4-1.dll|libgmodule-2.0-0.dll|libgobject-2.0-0.dll|libgomp-1.dll|libiconv-2.dll|"
        ${Retire} "libidn2-0.dll|libinih-0.dll|libintl-8.dll|libjbig-0.dll|libjpeg-8.dll|liblcms2-2.dll|"
        ${Retire} "liblensfun.dll|liblzma-5.dll|libnghttp2-14.dll|libnghttp3-9.dll|libngtcp2-16.dll|"
        ${Retire} "libngtcp2_crypto_ossl-0.dll|libpcre2-8-0.dll|libpng16-16.dll|libpsl-5.dll|libraw_r-25.dll|"
        ${Retire} "libsharpyuv-0.dll|libsigc-2.0-0.dll|libssh2-1.dll|libssl-4-x64.dll|libstdc++-6.dll|"
        ${Retire} "libsystre-0.dll|libtiff-6.dll|libtre-5.dll|libunistring-5.dll|libwebp-7.dll|libwinpthread-1.dll|"
        ${Retire} "libz-1.dll|libzstd.dll|openroom_rtengine.dll|zlib1.dll|"
        ${If} ${PlainDir} "$INSTDIR\rtengine\dcpprofiles"
          StrCpy $1 "$INSTDIR\rtengine\dcpprofiles"
          ${Retire} "CANON EOS 250D.dcp|CANON EOS 800D.dcp|CANON EOS M50.dcp|CANON POWERSHOT G5 X MARK II.dcp|"
          ${Retire} "Canon EOS 100D.dcp|Canon EOS 1300D.dcp|Canon EOS 20D.dcp|Canon EOS 400D.dcp|Canon EOS 40D.dcp|"
          ${Retire} "Canon EOS 450D.dcp|Canon EOS 50D.dcp|Canon EOS 550D.dcp|Canon EOS 5D Mark II.dcp|"
          ${Retire} "Canon EOS 5D Mark III.dcp|Canon EOS 5D Mark IV.dcp|Canon EOS 5D.dcp|Canon EOS 600D.dcp|"
          ${Retire} "Canon EOS 60D.dcp|Canon EOS 650D.dcp|Canon EOS 6D Mark II.dcp|Canon EOS 6D.dcp|"
          ${Retire} "Canon EOS 7D Mark II.dcp|Canon EOS 7D.dcp|Canon EOS 90D.dcp|Canon EOS D60.dcp|"
          ${Retire} "Canon EOS M6 Mark II.dcp|Canon EOS R.dcp|Canon EOS R5.dcp|Canon EOS R6.dcp|Canon EOS R8.dcp|"
          ${Retire} "Canon EOS RP.dcp|Canon EOS-1D Mark III.dcp|Canon EOS-1D X Mark III.dcp|"
          ${Retire} "Canon EOS-1Ds Mark II.dcp|Canon PowerShot G1 X Mark II.dcp|Canon PowerShot G10.dcp|"
          ${Retire} "Canon PowerShot G12.dcp|Canon PowerShot G7 X.dcp|Canon PowerShot S110.dcp|"
          ${Retire} "Canon PowerShot S120.dcp|FUJIFILM DBP for GX680.dcp|FUJIFILM FinePix F600EXR.dcp|"
          ${Retire} "FUJIFILM GFX 50R.dcp|FUJIFILM X-A5.dcp|FUJIFILM X-A7.dcp|FUJIFILM X-E3.dcp|FUJIFILM X-H1.dcp|"
          ${Retire} "FUJIFILM X-Pro2.dcp|FUJIFILM X-Pro3.dcp|FUJIFILM X-S1.dcp|FUJIFILM X-S10.dcp|FUJIFILM X-T1.dcp|"
          ${Retire} "FUJIFILM X-T10.dcp|FUJIFILM X-T2.dcp|FUJIFILM X-T20.dcp|FUJIFILM X-T3.dcp|FUJIFILM X-T30.dcp|"
          ${Retire} "FUJIFILM X-T4.dcp|FUJIFILM X100S.dcp|FUJIFILM X100T.dcp|Fujifilm FinePix S9500.dcp|"
          ${Retire} "Fujifilm X-E1.dcp|Fujifilm X-E2.dcp|LG Mobile LG-H815.dcp|Leaf Aptus 75.dcp|"
          ${Retire} "MINOLTA DYNAX 7D.dcp|NIKON COOLPIX P7800.dcp|NIKON D300.dcp|NIKON D3300.dcp|NIKON D50.dcp|"
          ${Retire} "NIKON D500.dcp|NIKON D5000.dcp|NIKON D5300.dcp|NIKON D5600.dcp|NIKON D600.dcp|NIKON D610.dcp|"
          ${Retire} "NIKON D700.dcp|NIKON D70s.dcp|NIKON D7100.dcp|NIKON D7200.dcp|NIKON D750.dcp|NIKON D7500.dcp|"
          ${Retire} "NIKON D80.dcp|NIKON D800.dcp|NIKON D800E.dcp|NIKON D810.dcp|NIKON D850.dcp|NIKON Z 5.dcp|"
          ${Retire} "NIKON Z 50.dcp|NIKON Z 6.dcp|NIKON Z 6_2.dcp|NIKON Z 7.dcp|NIKON Z 8.dcp|NIKON Z 9.dcp|"
          ${Retire} "NIKON Z F.dcp|Nikon D200.dcp|Nikon D3000.dcp|Nikon D3100.dcp|Nikon D3S.dcp|Nikon D5100.dcp|"
          ${Retire} "Nikon D7000.dcp|OLYMPUS E-510.dcp|OLYMPUS E-M1.dcp|OLYMPUS E-M10.dcp|OLYMPUS E-M1MarkII.dcp|"
          ${Retire} "OLYMPUS E-M5MarkII.dcp|Olympus E-1.dcp|Olympus E-520.dcp|Olympus E-M5.dcp|Olympus E-P2.dcp|"
          ${Retire} "Olympus XZ-1.dcp|PANASONIC DC-S5M2.dcp|PANASONIC DMC-LX100.dcp|PENTAX K-5 II.dcp|PENTAX K-5.dcp|"
          ${Retire} "PENTAX K-50.dcp|PENTAX K10D.dcp|Panasonic DC-G9.dcp|Panasonic DC-GX9.dcp|Panasonic DC-S1.dcp|"
          ${Retire} "Panasonic DC-S5.dcp|Panasonic DC-TZ91.dcp|Panasonic DMC-FZ1000.dcp|Panasonic DMC-FZ150.dcp|"
          ${Retire} "Panasonic DMC-FZ35.dcp|Panasonic DMC-FZ38.dcp|Panasonic DMC-G1.dcp|Panasonic DMC-G3.dcp|"
          ${Retire} "Panasonic DMC-G5.dcp|Panasonic DMC-GH1.dcp|Panasonic DMC-GH2.dcp|Panasonic DMC-GX7.dcp|"
          ${Retire} "Panasonic DMC-GX85.dcp|Pentax K-r.dcp|Pentax K200D.dcp|RICOH GR III.dcp|RICOH PENTAX K-1.dcp|"
          ${Retire} "RICOH PENTAX K-3.dcp|SONY DSC-RX100M6.dcp|SONY DSLR-A580.dcp|SONY ILCE-6000.dcp|"
          ${Retire} "SONY ILCE-6300.dcp|SONY ILCE-6400.dcp|SONY ILCE-6500.dcp|SONY ILCE-6600.dcp|SONY ILCE-7.dcp|"
          ${Retire} "SONY ILCE-7C.dcp|SONY ILCE-7M2.dcp|SONY ILCE-7M3.dcp|SONY ILCE-7M4.dcp|SONY ILCE-7RM3.dcp|"
          ${Retire} "SONY ILCE-7RM4.dcp|SONY ILCE-7SM3.dcp|SONY ILCE-9.dcp|SONY SLT-A99V.dcp|Sony DSLR-A700.dcp|"
          ${Retire} "Sony DSLR-A900.dcp|Sony NEX-5N.dcp|Sony SLT-A55V.dcp|YI TECHNOLOGY M1.dcp|"
          ${Retire} "camera_model_aliases.json|samsung SM-G930V.dcp|"
          RMDir "$1"
        ${EndIf}
        ${If} ${PlainDir} "$INSTDIR\rtengine\lensfun"
          StrCpy $1 "$INSTDIR\rtengine\lensfun"
          ${Retire} "6x6.xml|actioncams.xml|compact-canon.xml|compact-casio.xml|compact-fujifilm.xml|"
          ${Retire} "compact-kodak.xml|compact-konica-minolta.xml|compact-leica.xml|compact-nikon.xml|"
          ${Retire} "compact-olympus.xml|compact-panasonic.xml|compact-pentax.xml|compact-ricoh.xml|"
          ${Retire} "compact-samsung.xml|compact-sigma.xml|compact-sony.xml|contax.xml|generic.xml|mil-canon.xml|"
          ${Retire} "mil-fujifilm.xml|mil-hasselblad.xml|mil-leica.xml|mil-nikon.xml|mil-olympus.xml|"
          ${Retire} "mil-panasonic.xml|mil-pentax.xml|mil-samsung.xml|mil-samyang.xml|mil-sigma.xml|mil-sony.xml|"
          ${Retire} "mil-tamron.xml|mil-tokina.xml|mil-zeiss.xml|misc.xml|om-system.xml|rf-leica.xml|slr-canon.xml|"
          ${Retire} "slr-hasselblad.xml|slr-konica-minolta.xml|slr-leica.xml|slr-nikon.xml|slr-olympus.xml|"
          ${Retire} "slr-panasonic.xml|slr-pentax.xml|slr-ricoh.xml|slr-samsung.xml|slr-samyang.xml|"
          ${Retire} "slr-schneider.xml|slr-sigma.xml|slr-soligor.xml|slr-sony.xml|slr-tamron.xml|slr-tokina.xml|"
          ${Retire} "slr-ussr.xml|slr-vivitar.xml|slr-zeiss.xml|"
          RMDir "$1"
        ${EndIf}
        ${If} ${PlainDir} "$INSTDIR\rtengine\iccprofiles"
          ${If} ${PlainDir} "$INSTDIR\rtengine\iccprofiles\input"
            StrCpy $1 "$INSTDIR\rtengine\iccprofiles\input"
            ${Retire} "Canon EOS 20D.icc|Canon EOS 40D.icc|Canon EOS 450D.icc|Canon EOS 550D.icc|Canon EOS 5D.icc|"
            ${Retire} "Canon EOS-1D Mark III.icc|Canon PowerShot G10.icc|Canon PowerShot G12.icc|Nikon D200.icc|"
            ${Retire} "Nikon D3000.icc|Nikon D3100.icc|Nikon D3S.icc|Nikon D700.icc|Nikon D7000.icc|Olympus E-P2.icc|"
            ${Retire} "Panasonic DMC-FZ150.icc|Panasonic DMC-FZ35.icc|Panasonic DMC-FZ38.icc|Panasonic DMC-G1.icc|"
            ${Retire} "Panasonic DMC-G3.icc|Panasonic DMC-GH1.icc|Panasonic DMC-GH2.icc|Pentax K200D.icc|"
            ${Retire} "Sony DSLR-A700.icc|Sony DSLR-A900.icc|Sony SLT-A55V.icc|sd14-bl15-crop-matrix-gamma-wp10.icm|"
            ${Retire} "sd14-bl15-crop-matrix-gamma-wp11.icm|sd14-bl15-crop-matrix-gamma-wp12.icm|"
            ${Retire} "sd1_merrill_cloudy8140-CROP-WP10.icm|sd1_merrill_cloudy8140-CROP-WP11.icm|"
            ${Retire} "sd1_merrill_sunny8161-crop-wp10.icm|sd1_merrill_sunny8161-crop-wp11.icm|"
            ${Retire} "sd1_merrill_tungsten8130-CROP-WP10.icm|sd1_merrill_tungsten8130-CROP-WP11.icm|"
            RMDir "$1"
          ${EndIf}
          ${If} ${PlainDir} "$INSTDIR\rtengine\iccprofiles\output"
            StrCpy $1 "$INSTDIR\rtengine\iccprofiles\output"
            ${Retire} "DCI-P3 D65.icc|DCI-P3 Theater.icc|RTv2_ACES-AP0.icc|RTv2_ACES-AP1.icc|RTv2_Best.icc|"
            ${Retire} "RTv2_Beta.icc|RTv2_Bruce.icc|RTv2_Large.icc|RTv2_Medium.icc|RTv2_Rec2020.icc|RTv2_Wide.icc|"
            ${Retire} "RTv2_sRGB.icc|RTv4_ACES-AP0.icc|RTv4_ACES-AP1.icc|RTv4_Best.icc|RTv4_Beta.icc|RTv4_Bruce.icc|"
            ${Retire} "RTv4_Large.icc|RTv4_Medium.icc|RTv4_Rec2020.icc|RTv4_Wide.icc|RTv4_sRGB.icc|"
            RMDir "$1"
          ${EndIf}
          RMDir "$INSTDIR\rtengine\iccprofiles"
        ${EndIf}
        StrCpy $1 "$INSTDIR\rtengine"
        ${Retire} "camconst.json|lens-names.tsv|"
        RMDir "$1"
      ${EndIf}
    ${EndIf}
    Pop $1
    Pop $0
  ${EndIf}
!macroend
