using System;
using System.Collections.Generic;
using System.Drawing;
using System.IO;
using System.Threading;
using DisplayWeave;

// Hosts only the upstream outside-fit policy. The shell AppBar already determines
// the usable work area. No upstream preferences, native helpers or app rules are loaded.
internal static class Host
{
    private const string DesktopController = @"Local\DisplayWeave.Portable";

    private static int Main(string[] args)
    {
        int sidebarPid;
        if (args.Length != 2 || !Int32.TryParse(args[0], out sidebarPid)) return 2;
        string device = args[1];
        WindowManager.EnableDpiAwareness();
        Environment.SetEnvironmentVariable("DISPLAYWEAVE_INJECT_DEFAULT", null);
        Environment.SetEnvironmentVariable("DISPLAYWEAVE_CLIPHOST", null);

        bool created;
        Mutex controller;
        try { controller = new Mutex(true, DesktopController, out created); }
        catch (UnauthorizedAccessException)
        {
            Console.WriteLine("busy");
            return 20;
        }
        using (var gate = controller)
        {
            if (!created)
            {
                Console.WriteLine("busy");
                return 20;
            }
            try { return Run(sidebarPid, device); }
            catch (Exception)
            {
                Console.WriteLine("error");
                return 1;
            }
            finally { gate.ReleaseMutex(); }
        }
    }

    private static int Run(int sidebarPid, string device)
    {
        var layout = new LayoutSettings {
            MonitorDevice = device,
            UseWorkArea = true,
            AutomaticRegions = true,
            Zones = new List<Zone> { new Zone("Workspace", 0, 0, 1, 1) },
        };
        using (var engine = new FullscreenController())
        using (var stop = new ManualResetEvent(false))
        {
            // A closed pipe also restores windows when the sidebar's process exits unexpectedly.
            var reader = new Thread(delegate() {
                try { Console.ReadLine(); }
                catch (IOException) { }
                finally { stop.Set(); }
            });
            reader.IsBackground = true;
            reader.Start();
            Console.WriteLine("ready");
            while (!stop.WaitOne(0))
            {
                var candidates = WindowManager.ListWindows();
                candidates.RemoveAll(window => window.Identity.ProcessId == sidebarPid);
                engine.Tick(candidates, null, layout);
                stop.WaitOne(220);
            }
        }
        return 0;
    }
}
