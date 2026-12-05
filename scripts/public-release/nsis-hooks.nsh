; GeminiBridge installer lifecycle hooks.
; User data is preserved by default. Interactive uninstallers ask explicitly and
; default to No; silent uninstallers require /DELETEUSERDATA=1.
!include "FileFunc.nsh"
Var GeminiBridgeDeleteUserData

!macro NSIS_HOOK_PREUNINSTALL
  StrCpy $GeminiBridgeDeleteUserData "0"
  IfSilent GeminiBridgeSilentUninstall GeminiBridgePromptDeleteUserData
GeminiBridgePromptDeleteUserData:
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "同时删除已保存的 GeminiBridge Runtime API Key？" IDYES GeminiBridgeDeleteUserDataNow IDNO GeminiBridgeKeepUserData
GeminiBridgeSilentUninstall:
  ${GetOptions} $CMDLINE "/DELETEUSERDATA=" $GeminiBridgeDeleteUserData
  StrCmp $GeminiBridgeDeleteUserData "1" GeminiBridgeDeleteUserDataNow GeminiBridgeKeepUserData
GeminiBridgeDeleteUserDataNow:
  System::Call 'advapi32::CredDeleteW(w "GeminiBridgeGemini/RuntimeApiKey/runtime-api-key", i 1, i 0) i .r0'
GeminiBridgeKeepUserData:
!macroend
