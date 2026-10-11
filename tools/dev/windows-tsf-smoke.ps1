<#
.SYNOPSIS
    End-to-end acceptance run for the Windows three-part product.

.DESCRIPTION
    Opens a minimal WinForms host, activates the registered Yivacy profile, types
    a key sequence, and reports what the host document, the candidate window, and
    the loaded TSF DLL did. The JSON report and the bridge debug log land next to
    each other in build\ (both are local scratch files).

    Prerequisites:
      - the profile is registered and the bridge DLL is staged
        (.\tools\dev\bridge.ps1 -Register -Activate)
      - the engine server is running (.\tools\dev\server.ps1)
      - the candidate window is running (.\tools\dev\ui.ps1)

    With no server the IME must not swallow keys: the report then shows the keys
    arriving in the host document as literal text instead of a commit.

.EXAMPLE
    .\tools\dev\windows-tsf-smoke.ps1
    .\tools\dev\windows-tsf-smoke.ps1 -ReportPath build\smoke-after-bridge.json
#>
param(
    [string]$ReportPath = "$PSScriptRoot\..\..\build\windows-tsf-smoke.json",
    [string]$CandidateExe = ""
)
$ErrorActionPreference = 'Stop'
$env:YIVACY_TSF_DEBUG = '1'
$env:YIVACY_TSF_DEBUG_FILE = "$ReportPath.tsf.log"
$env:YIVACY_CANDIDATE_EXE = $CandidateExe
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$source = @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Windows.Forms;
public static class YivacyWindowsSmoke {
 [StructLayout(LayoutKind.Sequential)] public struct Profile {
  public uint type; public ushort lang; public Guid clsid, profile, category;
  public IntPtr substitute; public uint caps; public IntPtr hkl; public uint flags;
 }
 [DllImport("ole32.dll")] static extern int CoCreateInstance(ref Guid clsid, IntPtr outer, uint context, ref Guid iid, out IntPtr result);
 [DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
 static void Press(byte key) { keybd_event(key,0,0,UIntPtr.Zero); keybd_event(key,0,2,UIntPtr.Zero); }
 [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
 [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr hwnd);
 [DllImport("user32.dll")] static extern IntPtr FindWindow(string cls, string title);
 [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
 [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int GetProfile(IntPtr self,uint type,ushort lang,ref Guid cls,ref Guid profile,IntPtr hkl,out Profile result);
 [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int GetActive(IntPtr self,ref Guid category,out Profile result);
 [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int ActivateProfile(IntPtr self,uint type,ushort lang,ref Guid cls,ref Guid profile,IntPtr hkl,uint flags);
 [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate uint Release(IntPtr self);
 static IntPtr Slot(IntPtr self,int index) { return Marshal.ReadIntPtr(Marshal.ReadIntPtr(self), index*IntPtr.Size); }
 static string H(int hr) { return "0x"+unchecked((uint)hr).ToString("X8"); }
 public static Dictionary<string,object> Run() {
  var r=new Dictionary<string,object>(); r["pid"]=Process.GetCurrentProcess().Id;
  r["sta"]=System.Threading.Thread.CurrentThread.GetApartmentState().ToString();
  r["elevated"]=new System.Security.Principal.WindowsPrincipal(System.Security.Principal.WindowsIdentity.GetCurrent()).IsInRole(System.Security.Principal.WindowsBuiltInRole.Administrator);
  var cls=new Guid("81071ad1-bcf4-4ee4-a598-93cc8954dc01");
  var tip=new Guid("aa80e7f7-2021-11d2-93e0-0060b067b86e");
  IntPtr service; int hr=CoCreateInstance(ref cls,IntPtr.Zero,1,ref tip,out service);
  r["cocreate_tip"]=H(hr); if(service!=IntPtr.Zero)Marshal.GetDelegateForFunctionPointer<Release>(Slot(service,2))(service);
  var mc=new Guid("33c53a50-f456-4884-b049-85fd643ecfed"); var mi=new Guid("71c6e74c-0f28-11d8-a82a-00065b84435c");
  IntPtr mgr; hr=CoCreateInstance(ref mc,IntPtr.Zero,1,ref mi,out mgr);r["cocreate_profile_manager"]=H(hr);
  if(hr<0)return r;
  var id=new Guid("d2a68c89-6cc1-4cff-b287-3824632b346a");var category=new Guid("34745c63-b2f0-4784-8b67-5e12c8701a31");
  Profile registered;hr=Marshal.GetDelegateForFunctionPointer<GetProfile>(Slot(mgr,5))(mgr,1,0x0804,ref cls,ref id,IntPtr.Zero,out registered);
  r["get_profile"]=H(hr);r["profile_enabled"]=(registered.flags&2)!=0;
  var form=new Form();form.Text="Yivacy isolated IME smoke test";form.Width=600;form.Height=240;
  var edit=new RichTextBox();edit.Dock=DockStyle.Fill;edit.Multiline=true;form.Controls.Add(edit);
  var timer=new System.Windows.Forms.Timer();timer.Interval=800;int step=0;
  timer.Tick+=(s,e)=>{
   try {
    switch(step++) {
     case 0:
      form.TopMost=true;form.TopMost=true;form.Activate();SetForegroundWindow(form.Handle);edit.Focus();
      hr=Marshal.GetDelegateForFunctionPointer<ActivateProfile>(Slot(mgr,3))(mgr,1,0x0804,ref cls,ref id,IntPtr.Zero,0x10000001);
      r["activate_profile"]=H(hr);break;
     case 1:
      Profile active;hr=Marshal.GetDelegateForFunctionPointer<GetActive>(Slot(mgr,10))(mgr,ref category,out active);
      r["get_active_profile"]=H(hr);r["active_is_yivacy"]=hr>=0&&active.clsid==cls&&active.profile==id;
      r["host_foreground"]=GetForegroundWindow()==form.Handle;
      if(GetForegroundWindow()!=form.Handle){r["abort_reason"]="test_host_not_foreground";form.Close();break;}
      Press(0x53);Press(0x48);Press(0x55);break;
     case 2:
      r["candidate_visible_before_commit"]=false;for(int i=0;i<10;i++){if(IsWindowVisible(FindWindow(null,"Yivacy Candidates"))){r["candidate_visible_before_commit"]=true;break;}System.Threading.Thread.Sleep(100);}
      r["preedit_length"]=edit.TextLength;
      if(GetForegroundWindow()!=form.Handle){r["abort_reason"]="test_host_lost_foreground";form.Close();break;}
      Press(0x32);Press(0x0D);break;
     case 3:
      r["commit_length"]=edit.TextLength;r["commit_matches_expected"]=edit.Text=="\u6570";
      r["candidate_hidden_after_commit"]=!IsWindowVisible(FindWindow(null,"Yivacy Candidates"));
      Profile after;hr=Marshal.GetDelegateForFunctionPointer<GetActive>(Slot(mgr,10))(mgr,ref category,out after);
      r["profile_retained"]=hr>=0&&after.clsid==cls&&after.profile==id;
      r["dll_loaded_in_host"]=false;foreach(ProcessModule m in Process.GetCurrentProcess().Modules)if(m.ModuleName.Equals("yivacy_tsf.dll",StringComparison.OrdinalIgnoreCase))r["dll_loaded_in_host"]=true;
      form.Close();break;
    }
   }catch(Exception ex){r["error_type"]=ex.GetType().FullName;r["error_hresult"]=H(ex.HResult);form.Close();}
  };
  form.Shown+=(s,e)=>timer.Start();form.FormClosed+=(s,e)=>timer.Stop();Application.Run(form);
  timer.Dispose();form.Dispose();Marshal.GetDelegateForFunctionPointer<Release>(Slot(mgr,2))(mgr);return r;
 }
}
'@
Add-Type -TypeDefinition $source -ReferencedAssemblies System.Windows.Forms,System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$result = [YivacyWindowsSmoke]::Run()
$result | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $ReportPath -Encoding UTF8
