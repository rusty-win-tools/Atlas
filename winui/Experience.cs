using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private readonly TextBox query = new() { PlaceholderText = "File name or relative path", MaxLength = 512 };
    private readonly ComboBox library = new() { HorizontalAlignment = HorizontalAlignment.Stretch };
    private readonly ComboBox coverage = new() { ItemsSource = new[] { "All copy clues", "No other known", "Size only", "Hash match" }, SelectedIndex = 0, HorizontalAlignment = HorizontalAlignment.Stretch };
    private readonly CatalogPane catalog = new(), snapshots = new(), retrievals = new();
    private ListView results => catalog.List;
    private ListView volumes => snapshots.List;
    private ListView jobs => retrievals.List;
    private readonly TextBlock pageInfo = Caption("");
    private readonly TextBlock waiting = Caption("");
    private readonly Button previous = IconButton("\uE76B", "Previous files"), next = IconButton("\uE76C", "More files");
    private readonly TextBlock summary = Caption("Opening your offline catalog…");
    private readonly List<(Grid Area, TextBlock Label)> progressViews = [];
    private readonly DispatcherTimer timer = new(), debounce = new() { Interval = TimeSpan.FromMilliseconds(250) };
    private readonly List<object[]?> cursors = [null];
    private bool updatingFilters, loadingState, busy, initialized, resetSearch;
    private string volumeState = "", jobState = "";
    private long revision;
    private int searchId;

    private static TextBlock Detail(string text) => new() { Text = text, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };

    private sealed class CatalogPane
    {
        public readonly ListView List = new();
        private readonly Border inspector = Card(new Grid());
        private readonly Border empty = new() { VerticalAlignment = VerticalAlignment.Center };
        private readonly Grid pair;
        public readonly ScrollViewer View;

        public CatalogPane()
        {
            const double breakpoint = 684;
            var table = Card(List);
            table.Padding = new Thickness(8);
            pair = RustyUi.Pair(table, inspector, breakpoint, 1.45);
            View = new ScrollViewer { Content = new Grid { Children = { pair, empty } } };
            View.SizeChanged += (_, e) =>
            {
                double height = e.NewSize.Height;
                table.Height = inspector.Height = Math.Max(315, e.NewSize.Width < breakpoint ? (height - 12) / 2 : height);
            };
            Message("\uE8B7", "Opening the catalog…", "Checking saved snapshots and connections.");
        }

        public void Message(string glyph, string title, string explanation)
        {
            pair.Visibility = Visibility.Collapsed;
            empty.Child = RustyUi.Empty(glyph, title, explanation);
            empty.Visibility = Visibility.Visible;
        }

        public void Inspect(FrameworkElement body, params Button[] buttons)
        {
            empty.Visibility = Visibility.Collapsed;
            pair.Visibility = Visibility.Visible;
            inspector.Child = Rows(0, new ScrollViewer { Content = body }, RustyUi.Toolbar(buttons));
        }

        public void ClearSelection()
        {
            inspector.Child = WrapCaption("Choose a row to inspect its details.");
        }
    }

    private static Grid Rows(int fill, params FrameworkElement[] controls)
    {
        var grid = new Grid { RowSpacing = 10 };
        for (int i = 0; i < controls.Length; i++)
        {
            Grid.SetRow(controls[i], i);
            grid.RowDefinitions.Add(new RowDefinition { Height = i == fill ? new GridLength(1, GridUnitType.Star) : GridLength.Auto });
            grid.Children.Add(controls[i]);
        }
        return grid;
    }

    private static TextBlock WrapCaption(string text)
    {
        var note = Caption(text);
        note.TextWrapping = TextWrapping.Wrap;
        return note;
    }

    private static Grid Fact(string label, string value, bool numeric = false)
    {
        var reading = RustyUi.Cell(value, numeric: numeric);
        reading.TextWrapping = TextWrapping.Wrap;
        reading.TextTrimming = TextTrimming.None;
        reading.IsTextSelectionEnabled = true;
        return RustyUi.Cells((WrapCaption(label), 1), (reading, 1.8));
    }

    private static Grid Identity(string title, string path, string state)
    {
        var name = Heading(title);
        name.TextWrapping = TextWrapping.Wrap;
        name.IsTextSelectionEnabled = true;
        return Rows(-1, RustyUi.Badge(state), name, Detail(path));
    }

    private Grid ProgressView()
    {
        var text = RustyUi.Cell("", muted: true);
        var bar = new ProgressBar { IsIndeterminate = true, Width = 90 };
        var stop = ActionButton("Stop", async () =>
        {
            await CallAsync(new { op = "stop" });
            Notify("Stopping at the next safe point.");
        });
        var area = Row(bar, text, stop);
        area.Visibility = Visibility.Collapsed;
        progressViews.Add((area, text));
        return area;
    }

    private void BuildPages()
    {
        ReceivePathsAsync = ReviewFolder;
        CanClosePreviewAsync = () =>
        {
            if (busy || loadingState) Notify("Wait for the operation to finish or stop it before closing.", InfoBarSeverity.Warning);
            return Task.FromResult(!busy && !loadingState);
        };
        AutomationProperties.SetName(query, "Search the offline catalog");
        AutomationProperties.SetName(library, "Catalog folder");
        AutomationProperties.SetName(coverage, "Copy clue");
        AutomationProperties.SetName(results, "Cataloged files");
        AutomationProperties.SetName(volumes, "Cataloged folders and volumes");
        AutomationProperties.SetName(jobs, "Retrieval history");
        results.Header = TableLine("File", "Copy clue", "Size");
        volumes.Header = TableLine("Snapshot", "Connection", "Size");
        jobs.Header = TableLine("File to retrieve", "State", "Size");
        previous.IsEnabled = next.IsEnabled = false;
        previous.Click += async (_, _) => await GuardAsync(() => ChangePage(false));
        next.Click += async (_, _) => await GuardAsync(() => ChangePage(true));
        var clear = IconButton("\uE711", "Clear search and filters");
        clear.Click += (_, _) =>
        {
            query.Text = "";
            coverage.SelectedIndex = library.SelectedIndex = 0;
            query.Focus(FocusState.Keyboard);
        };
        var search = Row(new FontIcon { Glyph = "\uE721", FontSize = 17 }, query, clear);
        var filters = RustyUi.Pair(search, RustyUi.Cells((library, 1.25), (coverage, 1)), 650, 1.15);
        pageInfo.VerticalAlignment = summary.VerticalAlignment = waiting.VerticalAlignment = VerticalAlignment.Center;
        var pager = Row(previous, pageInfo, next);
        var counts = RustyUi.Cells((summary, 1), (pager, 1));
        counts.ColumnDefinitions[1].Width = GridLength.Auto;
        var files = Rows(3, filters, counts, ProgressView(), catalog.View);
        DropFolder(Root);
        Panel CatalogActions() => RustyUi.Toolbar(ActionButton("Add folder", PickFolder, true), ActionButton("Refresh", Refresh));
        AddPage("Catalog", "\uE8B7", files, Start, CatalogActions());
        var media = Rows(2, WrapCaption("The last successful snapshot stays searchable when a volume disconnects. Atlas does not back up files."),
            ProgressView(), snapshots.View);
        AddPage("Volumes", "\uEDA2", media, Start, CatalogActions());
        var requests = Rows(2, WrapCaption("Confirmed requests resume when both volumes are connected. Existing files are never overwritten."),
            ProgressView(), retrievals.View);
        AddPage("Retrievals", "\uE896", requests, Start, Row(waiting, new Grid(), ActionButton("Refresh connections", Refresh)));
        AddPage("Guide", "\uE897", Guide());
        query.TextChanged += (_, _) => ScheduleSearch();
        coverage.SelectionChanged += (_, _) => ScheduleSearch();
        library.SelectionChanged += (_, _) =>
        {
            ToolTipService.SetToolTip(library, (library.SelectedItem as ComboBoxItem)?.Content);
            ScheduleSearch();
        };
        results.SelectionChanged += (_, _) => ShowFile();
        volumes.SelectionChanged += (_, _) => ShowVolume();
        jobs.SelectionChanged += (_, _) => ShowJob();
        debounce.Tick += async (_, _) =>
        {
            debounce.Stop();
            bool reset = resetSearch;
            resetSearch = false;
            await GuardAsync(() => Search(reset));
        };
        timer.Tick += async (_, _) =>
        {
            if (!hostDialog && !hostClosing) await GuardAsync(Refresh);
        };
        AddAccelerator(VirtualKey.O, VirtualKeyModifiers.Control, async () => await GuardAsync(PickFolder));
        AddAccelerator(VirtualKey.F, VirtualKeyModifiers.Control, () => { GoTo(0); query.Focus(FocusState.Keyboard); query.SelectAll(); });
        AddAccelerator(VirtualKey.R, VirtualKeyModifiers.Control, async () => { if (hostIndex == 0) await GuardAsync(Retrieve); });
        AddAccelerator(VirtualKey.F5, VirtualKeyModifiers.None, async () => await GuardAsync(Refresh));
    }

    private static ScrollViewer Guide()
    {
        var overview = Card(Rows(-1, Heading("Build an offline catalog"),
            Detail("Choose one local folder or drive at a time. Atlas records names, sizes and dates in its separate WinUI profile. Links, offline placeholders, unreadable entries and Atlas storage are skipped. Rescanning replaces a snapshot only after success.")));
        var clues = Card(Rows(-1, Heading("Compare snapshots, not backups"),
            Fact("No other known", "No matching evidence on another cataloged volume."),
            Fact("Size only", "Matching sizes do not prove a copy exists."),
            Fact("Hash match", "Enable SHA-256 on both volumes. A match reflects the scan date, not current health."),
            WrapCaption("Multiple volumes can share one physical drive.")));
        var copy = Card(Rows(-1, Heading("Queue a verified copy"),
            Detail("Choose an existing destination even when the source is disconnected. Keep Atlas open to copy automatically once both volumes reconnect. A drive letter alone never identifies a volume. Atlas verifies the staged copy and never overwrites files. Metadata alone cannot detect edits preserving size and time.")));
        var keys = Card(Rows(-1, Heading("Shortcuts"), Fact("Ctrl+O", "Add folder or drive"), Fact("Ctrl+F", "Search the catalog"),
            Fact("Ctrl+R", "Retrieve selected file"), Fact("F5", "Refresh connections"), Fact("Ctrl+B", "Toggle navigation"),
            WrapCaption("Double-click to retrieve. Right-click for file actions.")));
        return new ScrollViewer { Content = RustyUi.Pair(Rows(-1, overview, clues), Rows(-1, copy, keys), 680) };
    }

    private void DropFolder(Grid grid)
    {
        grid.AllowDrop = true;
        grid.DragOver += (_, e) =>
        {
            if (!e.DataView.Contains(StandardDataFormats.StorageItems)) return;
            e.AcceptedOperation = DataPackageOperation.Copy;
            e.DragUIOverride.Caption = "Review folder for cataloging";
            e.Handled = true;
        };
        grid.Drop += async (_, e) =>
        {
            if (!e.DataView.Contains(StandardDataFormats.StorageItems)) return;
            var wait = e.GetDeferral();
            e.Handled = true;
            try
            {
                await GuardAsync(async () =>
                {
                    var items = await e.DataView.GetStorageItemsAsync();
                    await ReviewFolder(items.Select(item => item.Path).ToArray());
                });
            }
            finally { wait.Complete(); }
        };
    }

    private static string S(JsonElement row, string key) => row.GetProperty(key).ToString();
    private static long Id(JsonElement row) => row.GetProperty("id").GetInt64();
    private static JsonElement? Chosen(ListView list) => list.SelectedItem is ListViewItem { Tag: JsonElement data } ? data : null;
    private static JsonElement Require(ListView list, string name) => Chosen(list) ?? throw new InvalidOperationException($"Choose a {name} first.");
    private long? FilterId => (library.SelectedItem as ComboBoxItem)?.Tag as long?;
    private static Grid TableLine(string name, string state, string size, string? path = null, string? note = null, string? secondary = null)
    {
        bool header = path == null;
        StackPanel Cell(string value, string? hint, bool numeric = false)
        {
            var label = RustyUi.Cell(value, numeric, muted: header);
            var cell = new StackPanel { Spacing = 3, Children = { label } };
            if (hint != null) cell.Children.Add(RustyUi.Cell(hint, numeric, muted: true));
            return cell;
        }
        var line = RustyUi.Cells((Cell(name, path), 2.25), (Cell(state, note), 1.35), (Cell(size, secondary, true), 1));
        line.Padding = new Thickness(8, 7, 12, 7);
        return line;
    }

    private static ListViewItem Item(JsonElement row, string name, string path, string state, string note, string? secondary = null)
    {
        string size = S(row, "size");
        var item = new ListViewItem
        {
            Tag = row, Content = TableLine(name, state, size, path, note, secondary),
            Padding = new Thickness(0), Style = StyleFor("ResultItem")
        };
        ToolTipService.SetToolTip(item, $"{path}\n{state} · {note} · {size}");
        AutomationProperties.SetName(item, $"{name} · {path} · {state} · {note} · {size} {secondary}");
        return item;
    }

    private async Task Start()
    {
        if (!initialized) await Refresh();
    }

    private async Task Refresh()
    {
        if (loadingState || hostClosing) return;
        loadingState = true;
        timer.Stop();
        try
        {
            var data = await CallAsync(new { op = "status", runQueue = true });
            busy = data.GetProperty("busy").GetBoolean();
            foreach (var view in progressViews)
            {
                view.Area.Visibility = ShowIf(busy);
                view.Label.Text = S(data, "progress");
                ToolTipService.SetToolTip(view.Label, view.Label.Text);
            }
            if (!data.TryGetProperty("volumes", out var media)) return;
            var queue = data.GetProperty("jobs");
            if (volumeState != media.GetRawText())
            {
                volumeState = media.GetRawText();
                RenderVolumes(media);
            }
            if (jobState != queue.GetRawText())
            {
                jobState = queue.GetRawText();
                RenderJobs(queue);
            }
            if (data.GetProperty("message").GetString() is { } message) Notify(message, InfoBarSeverity.Success);
            if (data.GetProperty("error").GetString() is { } error) Notify(error, InfoBarSeverity.Error);
            if (!initialized || data.GetProperty("changed").GetBoolean()) ScheduleSearch();
            else if (data.GetProperty("connectionsChanged").GetBoolean()) ScheduleSearch(false);
            initialized = true;
        }
        finally
        {
            loadingState = false;
            timer.Interval = TimeSpan.FromMilliseconds(busy ? 240 : 4000);
            if (!hostClosing && (initialized || busy)) timer.Start();
        }
    }

    private void RenderVolumes(JsonElement data)
    {
        var selected = Chosen(volumes) is { } before ? Id(before) : 0;
        var filter = FilterId;
        updatingFilters = true;
        volumes.Items.Clear();
        library.Items.Clear();
        library.Items.Add(new ComboBoxItem { Content = "All folders" });
        library.SelectedIndex = 0;
        long count = 0;
        foreach (var v in data.EnumerateArray())
        {
            string online = v.GetProperty("connected").GetBoolean() ? "Connected" : "Offline";
            count += v.GetProperty("files").GetInt64();
            var item = Item(v, S(v, "title"), S(v, "path"), online, $"{v.GetProperty("skipped").GetInt64():N0} skipped",
                $"{v.GetProperty("files").GetInt64():N0} files");
            volumes.Items.Add(item);
            if (Id(v) == selected) volumes.SelectedItem = item;
            var choice = new ComboBoxItem { Content = $"{S(v, "path")}  ·  {S(v, "serial")}", Tag = Id(v) };
            ToolTipService.SetToolTip(choice, choice.Content);
            library.Items.Add(choice);
            if (Id(v) == filter) library.SelectedItem = choice;
        }
        if (volumes.Items.Count > 0 && volumes.SelectedIndex < 0) volumes.SelectedIndex = 0;
        updatingFilters = false;
        if (volumes.Items.Count == 0)
            snapshots.Message("\uEDA2", "No snapshots", "Add a local folder or drive to record its files, sizes and modification dates.");
        int offline = data.EnumerateArray().Count(v => !v.GetProperty("connected").GetBoolean());
        summary.Text = $"{count:N0} files in {data.GetArrayLength():N0} folders · {offline:N0} offline · Catalog, not a backup";
        ToolTipService.SetToolTip(summary, summary.Text);
    }

    private void RenderJobs(JsonElement data)
    {
        var selected = Chosen(jobs) is { } before ? Id(before) : 0;
        waiting.Text = $"{data.EnumerateArray().Count(job => S(job, "state") == "Waiting")} waiting";
        jobs.Items.Clear();
        foreach (var job in data.EnumerateArray())
        {
            var item = Item(job, S(job, "name"), S(job, "destination"), S(job, "state"), S(job, "details"));
            jobs.Items.Add(item);
            if (Id(job) == selected) jobs.SelectedItem = item;
        }
        if (jobs.Items.Count > 0 && jobs.SelectedIndex < 0) jobs.SelectedIndex = 0;
        if (jobs.Items.Count == 0)
            retrievals.Message("\uE896", "No retrievals yet", "Select a file in Catalog and choose Retrieve to queue a verified copy. Source files stay in place.");
    }

    private void ScheduleSearch(bool reset = true)
    {
        if (updatingFilters) return;
        resetSearch |= reset;
        searchId++;
        previous.IsEnabled = next.IsEnabled = false;
        debounce.Stop();
        debounce.Start();
    }

    private async Task Search(bool reset)
    {
        debounce.Stop();
        resetSearch = false;
        int requestId = ++searchId;
        var selected = reset ? null : Chosen(results);
        if (reset) { cursors.Clear(); cursors.Add(null); }
        previous.IsEnabled = next.IsEnabled = false;
        pageInfo.Text = "";
        results.Items.Clear();
        catalog.Message("\uE721", "Searching the catalog…", "Checking saved snapshots, including offline folders.");
        JsonElement data;
        try
        {
            var search = await CallAsync(new { op = "search", query = query.Text, coverage = coverage.SelectedItem?.ToString(), library = FilterId, after = cursors[^1] });
            var generation = search.GetProperty("revision").GetInt64();
            while (true)
            {
                if (requestId != searchId || hostClosing) return;
                data = await CallAsync(new { op = "results", revision = generation });
                if (requestId != searchId || hostClosing || data.TryGetProperty("stale", out _)) return;
                if (!data.TryGetProperty("pending", out _)) break;
                await Task.Delay(75);
            }
            revision = generation;
        }
        catch
        {
            if (requestId != searchId || hostClosing) return;
            catalog.Message("\uE721", "Search stopped", "Edit the search or clear the filters to try again.");
            throw;
        }
        foreach (var row in data.GetProperty("rows").EnumerateArray())
        {
            bool online = row.GetProperty("connected").GetBoolean();
            var item = Item(row, S(row, "name"), S(row, "path"), S(row, "coverage"), online ? "Connected" : "Offline", S(row, "serial"));
            item.DoubleTapped += async (_, _) => { results.SelectedItem = item; await GuardAsync(Retrieve); };
            var menu = new MenuFlyout();
            menu.Opening += (_, _) => results.SelectedItem = item;
            foreach (var (label, action) in new (string, Func<Task>)[] { ("Retrieve…", Retrieve), ("Copy path", CopyPath), ("Reveal in Explorer", Reveal) })
            {
                var command = new MenuFlyoutItem { Text = label, IsEnabled = online || label != "Reveal in Explorer" };
                command.Click += async (_, _) => await GuardAsync(action);
                menu.Items.Add(command);
            }
            item.ContextFlyout = menu;
            results.Items.Add(item);
            if (selected is { } previousFile && S(row, "library") == S(previousFile, "library") && S(row, "relative") == S(previousFile, "relative"))
                results.SelectedItem = item;
        }
        if (results.Items.Count != 0 && results.SelectedIndex < 0) results.SelectedIndex = 0;
        if (results.SelectedItem != null) results.ScrollIntoView(results.SelectedItem);
        if (results.Items.Count == 0)
        {
            if (volumes.Items.Count == 0)
                catalog.Message("\uE8B7", "Start a local catalog", "Add a folder (Ctrl+O) or drop one here. Review it before scanning. Saved names and paths remain searchable offline.");
            else if (query.Text.Length == 0 && coverage.SelectedIndex == 0 && FilterId == null)
                catalog.Message("\uEDA2", "No files in these snapshots", "Check skipped entries in Volumes or rescan a connected folder.");
            else catalog.Message("\uE721", "No matching files", "Try a shorter name or clear the folder and copy clue filters.");
        }
        pageInfo.Text = results.Items.Count == 0 ? "" : $"Page {cursors.Count:N0}  ·  {results.Items.Count:N0} shown";
        previous.IsEnabled = cursors.Count > 1;
        next.IsEnabled = data.GetProperty("more").GetBoolean();
        previous.Visibility = next.Visibility = ShowIf(previous.IsEnabled || next.IsEnabled);
    }

    private async Task ChangePage(bool forward)
    {
        if (forward)
        {
            var last = (JsonElement)((ListViewItem)results.Items[results.Items.Count - 1]).Tag;
            cursors.Add([last.GetProperty("library").GetInt64(), S(last, "relative")]);
        }
        else if (cursors.Count > 1) cursors.RemoveAt(cursors.Count - 1);
        await Search(false);
    }

    private void ShowFile()
    {
        if (Chosen(results) is not { } file) { catalog.ClearSelection(); return; }
        bool connected = file.GetProperty("connected").GetBoolean();
        string clue = S(file, "coverage");
        string explanation = clue switch
        {
            "Hash match" => "The fingerprints matched on another volume at scan time. This does not confirm current availability.",
            "Size only" => "Another volume has a file of this size. That alone is not proof of a copy.",
            _ => "No evidence of a matching file was recorded on another cataloged volume."
        };
        string hash = file.GetProperty("hash").GetString() ?? "Not recorded";
        var details = Rows(-1, Identity(S(file, "name"), S(file, "path"), connected ? "Connected" : "Offline"),
            Fact("Volume", S(file, "volume")), Fact("Last seen", S(file, "seen")),
            Fact("Modified", S(file, "modified")), Fact("Size", S(file, "size"), true),
            RustyUi.Inset(Rows(-1, Heading(clue), WrapCaption(explanation))), Caption("SHA-256"), Detail(hash));
        var reveal = ActionButton("Reveal in Explorer", Reveal);
        reveal.IsEnabled = connected;
        catalog.Inspect(details, ActionButton("Retrieve…", Retrieve, true), reveal, ActionButton("Copy last known path", CopyPath));
    }

    private void ShowVolume()
    {
        if (Chosen(volumes) is not { } v) { snapshots.ClearSelection(); return; }
        bool connected = v.GetProperty("connected").GetBoolean();
        long files = v.GetProperty("files").GetInt64();
        long hashed = v.GetProperty("hashed").GetInt64();
        FrameworkElement mode = v.GetProperty("verify").GetBoolean()
            ? Rows(-1, Fact("Fingerprints", $"{hashed:N0}", true), Fact("Unreadable", $"{files - hashed:N0}", true))
            : Fact("Scan mode", "Metadata only");
        var details = Rows(-1, Identity(S(v, "title"), S(v, "path"), connected ? "Connected" : "Offline"),
            Fact("Scanned", S(v, "scanned")), Fact("Last seen", S(v, "seen")),
            RustyUi.Inset(Rows(-1, Fact("Files", $"{files:N0}", true), Fact("Size", S(v, "size"), true),
                Fact("Skipped", $"{v.GetProperty("skipped").GetInt64():N0}", true), mode)),
            Caption("Volume ID"), Detail(S(v, "guid")));
        var rescan = ActionButton("Rescan…", Rescan);
        rescan.IsEnabled = connected;
        snapshots.Inspect(details, ActionButton("Show files", ShowLibrary, true), rescan, ActionButton("Forget…", Forget));
    }

    private void ShowJob()
    {
        if (Chosen(jobs) is not { } job) { retrievals.ClearSelection(); return; }
        string state = S(job, "state");
        var details = Rows(-1, Identity(S(job, "name"), S(job, "details"), state), Fact("Size", S(job, "size"), true),
            RustyUi.Inset(Rows(-1, Caption($"From · {S(job, "fromVolume")}"), Detail(S(job, "source")))),
            RustyUi.Inset(Rows(-1, Caption($"To · {S(job, "toVolume")}"), Detail(S(job, "destination")))));
        var retry = ActionButton("Retry failed copy", Retry);
        retry.Visibility = ShowIf(state == "Failed");
        retrievals.Inspect(details, retry, ActionButton("Remove request…", RemoveJob));
    }

    private async Task ShowLibrary()
    {
        long id = Id(Require(volumes, "snapshot"));
        updatingFilters = true;
        library.SelectedItem = library.Items.Cast<ComboBoxItem>().First(x => x.Tag as long? == id);
        query.Text = "";
        coverage.SelectedIndex = 0;
        updatingFilters = false;
        GoTo(0);
        await Search(true);
    }

    private Task<JsonElement> CheckFolder(string[] paths) => CallAsync(new { op = "checkFolder", paths });

    private async Task<JsonElement?> ChooseFolder(string title)
    {
        if (hostDialog || hostClosing) return null;
        var address = new TextBox { PlaceholderText = @"D:\Archive", MaxLength = 4096 };
        AutomationProperties.SetName(address, "Existing local folder or drive root");
        var validation = Detail("");
        JsonElement? review = null;
        var browse = ActionButton("Browse…", async () =>
        {
            if (await OpenFolderAsync() is { } path) address.Text = path;
        });
        var dialog = new ContentDialog
        {
            XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme, Title = title, PrimaryButtonText = "Review", CloseButtonText = "Cancel",
            IsPrimaryButtonEnabled = false, Content = new ScrollViewer
            {
                Content = Rows(-1, Detail("Enter a full local folder path or a drive root, or browse for a folder."),
                    Row(new FontIcon { Glyph = "\uE8B7", FontSize = 16 }, address, browse), validation)
            }
        };
        address.TextChanged += (_, _) => dialog.IsPrimaryButtonEnabled = !string.IsNullOrWhiteSpace(address.Text);
        dialog.PrimaryButtonClick += async (_, args) =>
        {
            var wait = args.GetDeferral();
            try { review = await CheckFolder([address.Text]); }
            catch (Exception error) { args.Cancel = true; validation.Text = error.Message; }
            finally { wait.Complete(); }
        };
        hostDialog = true;
        try { return await dialog.ShowAsync() == ContentDialogResult.Primary ? review : null; }
        finally { hostDialog = false; }
    }

    private async Task PickFolder()
    {
        if (await ChooseFolder("Add folder or drive") is { } review) await Scan(review);
    }

    private async Task ReviewFolder(string[] paths) => await Scan(await CheckFolder(paths));

    private async Task Rescan()
    {
        var selected = Require(volumes, "snapshot");
        if (!selected.GetProperty("connected").GetBoolean()) throw new InvalidOperationException("Reconnect this volume before rescanning.");
        var review = await CheckFolder([S(selected, "path")]);
        if (review.GetProperty("existing").ValueKind != JsonValueKind.Number || review.GetProperty("existing").GetInt64() != Id(selected))
            throw new InvalidOperationException("The volume or folder changed. Refresh the connections.");
        await Scan(review);
    }

    private async Task Scan(JsonElement review)
    {
        if (busy) throw new InvalidOperationException("Wait for the current operation or stop it first.");
        if (hostDialog || hostClosing) return;
        string path = S(review, "path");
        long? id = review.GetProperty("existing").ValueKind == JsonValueKind.Number ? review.GetProperty("existing").GetInt64() : null;
        var fingerprint = new CheckBox { Content = "Read contents for SHA-256 fingerprints", IsChecked = review.GetProperty("verify").GetBoolean() };
        var body = new StackPanel { Spacing = 10, Children =
        {
            RustyUi.Inset(Rows(-1, WrapCaption(S(review, "title")), Detail(path))), Detail("Records local names, file sizes and modification times. Links and offline placeholders are skipped."),
            fingerprint, Detail(id.HasValue ? "The old snapshot is replaced only on success. Inaccessible files may disappear from the index." : "Fingerprints take longer and help verify copies.")
        } };
        var prompt = new ContentDialog
        {
            XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme, Title = id.HasValue ? "Replace snapshot?" : "Catalog this folder?",
            Content = new ScrollViewer { Content = body }, PrimaryButtonText = id.HasValue ? "Rescan" : "Scan", CloseButtonText = "Cancel", DefaultButton = ContentDialogButton.Close
        };
        hostDialog = true;
        try { if (await prompt.ShowAsync() != ContentDialogResult.Primary) return; }
        finally { hostDialog = false; }
        await CallAsync(new { op = id.HasValue ? "rescan" : "scan", id, path, review, verify = fingerprint.IsChecked == true, confirmed = true });
        if (hostIndex is not (0 or 1)) GoTo(1);
        await Refresh();
    }

    private async Task Forget()
    {
        var v = Require(volumes, "snapshot");
        if (!await ConfirmAsync("Forget snapshot?", $"{S(v, "path")}\n\nOnly catalog metadata is removed. Files and retrieval requests remain.", "Forget")) return;
        await CallAsync(new { op = "forget", id = Id(v), confirmed = true });
        await Refresh();
    }

    private async Task Retrieve()
    {
        var selected = Require(results, "cataloged file");
        long generation = revision;
        if (busy) throw new InvalidOperationException("Wait for the current operation or stop it first.");
        if (await ChooseFolder("Retrieve to existing folder") is not { } review) return;
        string path = S(review, "path");
        string destination = Path.Combine(path, S(selected, "name"));
        var warning = selected.GetProperty("hash").ValueKind == JsonValueKind.Null ?
            "Only size and time were recorded. Edits preserving both cannot be detected." : "The saved SHA-256 fingerprint must match.";
        if (!await ConfirmAsync("Queue copy?", $"{S(selected, "volume")}\n{S(selected, "path")}\n\n→ {S(review, "title")}\n{destination}\n\n{warning}\n\nCopies automatically when both volumes are connected, including after restart. Existing names stop the copy.", "Queue copy")) return;
        await CallAsync(new { op = "queue", revision = generation, library = selected.GetProperty("library").GetInt64(), relative = S(selected, "relative"), path, review, confirmed = true });
        GoTo(2);
        await Refresh();
    }

    private async Task Reveal()
    {
        var file = Require(results, "cataloged file");
        if (!file.GetProperty("connected").GetBoolean()) throw new InvalidOperationException("Reconnect this volume before revealing the file.");
        await CallAsync(new { op = "reveal", revision, library = file.GetProperty("library").GetInt64(), relative = S(file, "relative") });
    }

    private Task CopyPath()
    {
        var data = new DataPackage();
        data.SetText(S(Require(results, "cataloged file"), "path"));
        Clipboard.SetContent(data);
        Notify("Last known path copied.");
        return Task.CompletedTask;
    }

    private async Task Retry()
    {
        var job = Require(jobs, "failed retrieval");
        if (S(job, "state") != "Failed") throw new InvalidOperationException("Only failed copies can be retried.");
        if (!await ConfirmAsync("Retry copy?", $"{S(job, "source")}\n→ {S(job, "destination")}\n\nNo existing file will be replaced.", "Retry")) return;
        await CallAsync(new { op = "retry", id = Id(job), confirmed = true });
        await Refresh();
    }

    private async Task RemoveJob()
    {
        var job = Require(jobs, "retrieval");
        if (!await ConfirmAsync("Remove request?", $"{S(job, "name")}\n\nFiles already copied are not removed.", "Remove")) return;
        await CallAsync(new { op = "remove", id = Id(job), confirmed = true });
        await Refresh();
    }

    partial void OnPreviewClosed()
    {
        timer.Stop();
        debounce.Stop();
    }
}
