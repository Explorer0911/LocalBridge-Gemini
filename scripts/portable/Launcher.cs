using System;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Reflection;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Windows.Forms;

[assembly: AssemblyTitle("GeminiWebBridge")]
[assembly: AssemblyProduct("GeminiWebBridge")]

internal static class Launcher {
    private const string ProductName = "GeminiWebBridge";
    [STAThread]
    private static int Main(string[] args) {
        try {
            bool check = args.Length == 1 && args[0] == "--verify";
            if (!check && args.Length != 0) throw new ArgumentException("参数无效。");
            if (new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator))
                throw new InvalidOperationException("请使用普通用户权限启动便携版。");
            using (Stream archive = Assembly.GetExecutingAssembly().GetManifestResourceStream("payload.zip")) {
                string tag;
                using (SHA256 sha = SHA256.Create())
                    tag = BitConverter.ToString(sha.ComputeHash(archive)).Replace("-", "");
                archive.Position = 0;
                string parent = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                    "Gemini Web Bridge", "portable");
                Directory.CreateDirectory(parent);
                string root = Path.Combine(parent, tag);
                using (ZipArchive zip = new ZipArchive(archive, ZipArchiveMode.Read)) {
                    if (!Directory.Exists(root)) {
                        string stage = Path.Combine(parent, Guid.NewGuid().ToString("N"));
                        Directory.CreateDirectory(stage);
                        try {
                            zip.ExtractToDirectory(stage);
                            try { Directory.Move(stage, root); }
                            catch (IOException) { if (!Directory.Exists(root)) throw; }
                        } finally { if (Directory.Exists(stage)) Directory.Delete(stage, true); }
                    }
                    if (check) {
                        foreach (ZipArchiveEntry entry in zip.Entries) {
                            if (entry.Name.Length == 0) continue;
                            using (Stream source = entry.Open())
                            using (Stream file = File.OpenRead(Path.Combine(root, entry.FullName)))
                            using (SHA256 sha = SHA256.Create())
                                if (!Convert.ToBase64String(sha.ComputeHash(source)).Equals(Convert.ToBase64String(sha.ComputeHash(file))))
                                    throw new IOException("文件校验失败：" + entry.FullName);
                        }
                        return 0;
                    }
                }
                Process.Start(new ProcessStartInfo(Path.Combine(root, ProductName + ".exe")) {
                    WorkingDirectory = root, UseShellExecute = false
                });
            }
            return 0;
        } catch (Exception e) {
            if (Array.IndexOf(args, "--verify") < 0)
                MessageBox.Show(e.Message, ProductName, MessageBoxButtons.OK, MessageBoxIcon.Error);
            Console.Error.WriteLine(e.Message);
            return 1;
        }
    }
}
