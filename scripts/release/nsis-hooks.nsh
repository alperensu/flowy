; Flowy kaldırıcısı: "Windows ile başlat" girdisini (HKCU\...\Run\Flowy) siler.
!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Flowy"
!macroend
