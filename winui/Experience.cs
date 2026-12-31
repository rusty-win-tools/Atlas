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
    private readonly ComboBox library = new() { MinWidth = 150, MaxWidth = 240 };
    private readonly ComboBox coverage = new() { ItemsSource = new[] { "All copy clues", "No other known", "Size only", "Hash match" }, SelectedIndex = 0 };
    private readonly ListView results = new(), volumes = new(), jobs = new();
    private readonly TextBlock pageInfo = Caption("");
    private readonly TextBlock waiting = Caption("");
    private readonly Button previous = IconButton("\uE76B", "Previous files"), next = IconButton("\uE76C", "More files");
    private readonly TextBlock summary = Caption("Opening your offline catalog…");
    private readonly TextBlock fileTitle = Heading("Choose a file");
    private readonly TextBlock fileDetails = Detail("");
    private readonly TextBlock volumeDetails = Detail("Choose a volume to review its last snapshot.");
    private readonly TextBlock jobDetails = Detail("Queue a copy from Catalog. No files are moved.");
    private readonly TextBlock noFiles = Caption("Loading…"), noVolumes = Caption("Add a local folder to create a snapshot."), noJobs = Caption("No retrievals yet.");
    private readonly List<(TextBlock Label, ProgressBar Bar, Button Stop)> progressViews = [];
    private readonly DispatcherTimer timer = new(), debounce = new() { Interval = TimeSpan.FromMilliseconds(250) };
    private readonly List<object[]?> cursors = [null];
    private bool updatingFilters, loadingState, busy, initialized, resetSearch;
    private string volumeState = "", jobState = "";
    private long revision;
    private int searchId;

    private static TextBlock Detail(string text) => new() { Text = text, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };

    private static StackPanel Line(params FrameworkElement[] controls)
    {
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, VerticalAlignment = VerticalAlignment.Center };
        foreach (var control in controls) row.Children.Add(control);
        return row;
    }

    private static Grid Split(FrameworkElement list, FrameworkElement detail)
    {
        var grid = new Grid { ColumnSpacing = 12 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1.55, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition());
        Grid.SetColumn(detail, 1);
        grid.Children.Add(list);
        grid.Children.Add(detail);
        return grid;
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

    private static Border ListPanel(ListView list, TextBlock empty)
    {
        empty.HorizontalAlignment = HorizontalAlignment.Center;
        empty.VerticalAlignment = VerticalAlignment.Center;
        empty.IsHitTestVisible = false;
        return Card(new Grid { Children = { list, empty } });
    }

    private static Border Details(params FrameworkElement[] controls)
    {
        var body = new StackPanel { Spacing = 12 };
        foreach (var item in controls) body.Children.Add(item);
        return Card(new ScrollViewer { Content = body });
    }

    private Grid ProgressView()
    {
        var text = Caption("");
        var bar = new ProgressBar { IsIndeterminate = true };
        var stop = ActionButton("Stop", async () =>
        {
            await CallAsync(new { op = "stop" });
            Notify("Stopping at the next safe point.");
        });
        progressViews.Add((text, bar, stop));
        text.Visibility = bar.Visibility = stop.Visibility = Visibility.Collapsed;
        return Row(bar, text, stop);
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
        fileTitle.TextTrimming = TextTrimming.CharacterEllipsis;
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
        var filePane = Details(fileTitle, fileDetails, ActionButton("Retrieve…", Retrieve, true),
            ActionButton("Reveal in Explorer", Reveal), ActionButton("Copy last known path", CopyPath),
            Caption("About copy clues"), Detail("Size only is not proof of a copy. A hash match refers to a scan on another volume, not to current availability."));
        var catalog = Rows(3, Row(new FontIcon { Glyph = "\uE721", FontSize = 18 }, query, Line(clear, library, coverage)),
            summary, ProgressView(), Split(ListPanel(results, noFiles), filePane), Line(previous, pageInfo, next));
        DropFolder(Root);
        AddPage("Catalog", "\uE8B7", catalog, Start, Line(ActionButton("Add folder", PickFolder, true), ActionButton("Refresh", Refresh)));
        var media = Rows(2, Detail("Last successful snapshots remain searchable when a volume is disconnected. Atlas does not back up files."), ProgressView(),
            Split(ListPanel(volumes, noVolumes), Details(Heading("Snapshot"), volumeDetails, ActionButton("Show files", ShowLibrary, true),
                ActionButton("Rescan…", Rescan), ActionButton("Forget…", Forget))));
        AddPage("Volumes", "\uEDA2", media, Start, Line(ActionButton("Add folder", PickFolder, true), ActionButton("Refresh", Refresh)));
        var requests = Rows(2, Detail("Confirmed requests resume when both volumes are connected. Existing files are never overwritten."), ProgressView(),
            Split(ListPanel(jobs, noJobs), Details(Heading("Copy request"), jobDetails,
                ActionButton("Retry failed copy", Retry), ActionButton("Remove request…", RemoveJob))));
        AddPage("Retrievals", "\uE896", requests, Start, Line(waiting, ActionButton("Refresh connections", Refresh)));
        AddPage("Guide", "\uE897", Details(
            Heading("Build an offline catalog"), Detail("Choose one local folder or drive at a time. Atlas records names, sizes and dates in its separate WinUI profile. Links, offline placeholders, unreadable entries and Atlas storage are skipped. Rescanning replaces a snapshot only after success."),
            Heading("Compare snapshots, not backups"), Detail("No other known means there is no matching evidence on a different cataloged volume. Size only is inconclusive. For a hash match, enable SHA-256 on both volumes. A match reflects the scan date, not current health. Volumes can share a physical drive."),
            Heading("Queue a verified copy"), Detail("Choose an existing destination even when the source is disconnected. Keep Atlas open to copy automatically once both volumes reconnect. A drive letter alone never identifies a volume. Atlas verifies the staged copy and never overwrites files. Metadata alone cannot detect edits preserving size and time."),
            Heading("Shortcuts"), Detail("Ctrl+O   Add folder or drive\nCtrl+F   Search the catalog\nCtrl+R   Retrieve selected file\nF5   Refresh connections\nCtrl+B   Toggle navigation\nDouble-click to retrieve. Right-click for file actions.")));
        query.TextChanged += (_, _) => ScheduleSearch();
        coverage.SelectionChanged += (_, _) => ScheduleSearch();
        library.SelectionChanged += (_, _) => ScheduleSearch();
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
    private static ListViewItem Item(JsonElement row, string name, string detail, string badge)
    {
        var content = new StackPanel { Spacing = 3, Children = { Label(name), Caption(detail), Caption(badge) } };
        var item = new ListViewItem { Tag = row, Content = content, Padding = new Thickness(6, 9, 6, 9), HorizontalContentAlignment = HorizontalAlignment.Stretch };
        ToolTipService.SetToolTip(item, detail);
        AutomationProperties.SetName(item, $"{name} · {detail} · {badge}");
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
                view.Label.Visibility = view.Bar.Visibility = view.Stop.Visibility = ShowIf(busy);
                view.Label.Text = S(data, "progress");
                view.Bar.Width = 90;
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
            var item = Item(v, $"{online} · {S(v, "title")}", S(v, "path"), $"{S(v, "files")} files · {S(v, "size")} · {S(v, "skipped")} skipped");
            volumes.Items.Add(item);
            if (Id(v) == selected) volumes.SelectedItem = item;
            var choice = new ComboBoxItem { Content = $"{S(v, "path")}  ·  {S(v, "serial")}", Tag = Id(v) };
            library.Items.Add(choice);
            if (Id(v) == filter) library.SelectedItem = choice;
        }
        if (volumes.Items.Count > 0 && volumes.SelectedIndex < 0) volumes.SelectedIndex = 0;
        updatingFilters = false;
        noVolumes.Visibility = ShowIf(volumes.Items.Count == 0);
        summary.Text = $"{count:N0} files · {data.GetArrayLength()} folders · Local catalog, not a backup";
    }

    private void RenderJobs(JsonElement data)
    {
        var selected = Chosen(jobs) is { } before ? Id(before) : 0;
        waiting.Text = $"{data.EnumerateArray().Count(job => S(job, "state") == "Waiting")} waiting";
        jobs.Items.Clear();
        foreach (var job in data.EnumerateArray())
        {
            var item = Item(job, $"{S(job, "state")} · {S(job, "name")}", S(job, "destination"), $"{S(job, "size")} · {S(job, "details")}");
            jobs.Items.Add(item);
            if (Id(job) == selected) jobs.SelectedItem = item;
        }
        if (jobs.Items.Count > 0 && jobs.SelectedIndex < 0) jobs.SelectedIndex = 0;
        noJobs.Visibility = ShowIf(jobs.Items.Count == 0);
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
        pageInfo.Text = "Searching…";
        results.Items.Clear();
        noFiles.Text = "Searching the local catalog…";
        noFiles.Visibility = Visibility.Visible;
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
            pageInfo.Text = "Search stopped";
            noFiles.Text = "Edit your search to try again.";
            throw;
        }
        foreach (var row in data.GetProperty("rows").EnumerateArray())
        {
            bool online = row.GetProperty("connected").GetBoolean();
            var item = Item(row, S(row, "name"), S(row, "path"), $"{S(row, "size")}  ·  {S(row, "coverage")}  ·  {S(row, "serial")} {(online ? "online" : "offline")}");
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
        noFiles.Text = volumes.Items.Count == 0 ? "Add or drop a folder to catalog it." : "No matching files.";
        noFiles.Visibility = ShowIf(results.Items.Count == 0);
        pageInfo.Text = $"Page {cursors.Count}  ·  {results.Items.Count} files";
        previous.IsEnabled = cursors.Count > 1;
        next.IsEnabled = data.GetProperty("more").GetBoolean();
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
        if (Chosen(results) is not { } file) { fileTitle.Text = "Choose a file"; fileDetails.Text = ""; return; }
        fileTitle.Text = S(file, "name");
        string hash = file.GetProperty("hash").GetString() ?? "Not recorded";
        string state = file.GetProperty("connected").GetBoolean() ? "Connected" : $"Offline · Last seen {S(file, "seen")}";
        fileDetails.Text = $"{S(file, "volume")}\n{state}\n{S(file, "path")}\n\n{S(file, "size")} · {S(file, "modified")}\n{S(file, "coverage")}\n\nSHA-256\n{hash}";
    }

    private void ShowVolume()
    {
        if (Chosen(volumes) is not { } v) { volumeDetails.Text = "Choose a volume."; return; }
        string mode = v.GetProperty("verify").GetBoolean()
            ? $"{S(v, "hashed")} fingerprints · {v.GetProperty("files").GetInt64() - v.GetProperty("hashed").GetInt64()} unreadable"
            : "Metadata only";
        volumeDetails.Text = $"{S(v, "title")}\n{S(v, "path")}\n\nScanned {S(v, "scanned")}\nLast seen {S(v, "seen")}\n{S(v, "files")} files · {S(v, "size")}\n{mode} · {S(v, "skipped")} skipped\n\n{S(v, "guid")}";
    }

    private void ShowJob()
    {
        jobDetails.Text = Chosen(jobs) is { } j
            ? $"{S(j, "state")} · {S(j, "size")}\n{S(j, "details")}\n\nFrom · {S(j, "fromVolume")}\n{S(j, "source")}\n\nTo · {S(j, "toVolume")}\n{S(j, "destination")}"
            : "Select a request.";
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
            XamlRoot = Root.XamlRoot, Title = title, PrimaryButtonText = "Review", CloseButtonText = "Cancel",
            IsPrimaryButtonEnabled = false, Content = new StackPanel { Spacing = 10, Children =
            {
                Detail("Enter a full local folder path or a drive root, or browse for a folder."),
                Row(new Grid(), address, browse), validation
            } }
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
            Detail($"{S(review, "title")}\n{path}"), Detail("Records local names, file sizes and modification times. Links and offline placeholders are skipped."),
            fingerprint, Detail(id.HasValue ? "The old snapshot is replaced only on success. Inaccessible files may disappear from the index." : "Fingerprints take longer and help verify copies.")
        } };
        var prompt = new ContentDialog
        {
            XamlRoot = Root.XamlRoot, Title = id.HasValue ? "Replace snapshot?" : "Catalog this folder?",
            Content = body, PrimaryButtonText = id.HasValue ? "Rescan" : "Scan", CloseButtonText = "Cancel", DefaultButton = ContentDialogButton.Close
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
