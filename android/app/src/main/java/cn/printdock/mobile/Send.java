package cn.printdock.mobile;

import static cn.printdock.mobile.Data.*;
import static cn.printdock.mobile.Screen.*;

import android.graphics.Color;
import android.net.Uri;
import android.widget.*;

import org.json.*;

import java.util.*;

final class Send extends Page {
    private final JSONObject job, device, entry;
    private final boolean stored;
    private JSONObject data, printer;
    private String preferred;
    private int plate;
    private boolean consumed;
    private List<JSONObject> tools;
    private final Map<Integer, JSONObject> choices = new HashMap<>();
    private CheckBox confirm;
    private TextView submit;

    Send(MainActivity a, JSONObject job, String preferred) {
        super(a, "核对打印任务", 1, false);
        this.job = job;
        this.preferred = preferred;
        device = null;
        entry = null;
        stored = false;
        tool(R.drawable.ic_refresh_cw, "刷新设备", this::activated);
    }

    Send(MainActivity a, JSONObject p, JSONObject item, int index) {
        super(a, "机内文件", 0, false);
        device = p;
        entry = item;
        plate = index;
        job = null;
        stored = true;
        tool(R.drawable.ic_refresh_cw, "重新读取文件", this::activated);
    }

    @Override
    void activated() {
        if (consumed) return;
        clear();
        loading(stored ? "正在读取机内文件" : "检查设备与耗材，尚未发送");
        fetch(
                () ->
                        api.get(
                                stored
                                        ? route(device) + "/files/" + Uri.encode(req(entry, "key"))
                                        : job(job) + "/targets"),
                response -> {
                    data = response;
                    if (stored && KX.equals(optional(device, "model"))) kxFile();
                    else render();
                },
                reason -> failed(reason, this::activated));
    }

    private void kxFile() {
        clear();
        LinearLayout info = card();
        label(info, req(entry, "name"));
        desc(info, printerName(device));
        String preview = optional(data, "preview");
        if (preview != null && preview.startsWith("data:image/jpeg;base64,")) {
            ImageView picture = new ImageView(a);
            picture.setAdjustViewBounds(true);
            info.addView(picture, FILL, dp(182));
            try {
                picture.setImageBitmap(
                        Dock.decode(
                                android.util.Base64.decode(
                                        preview.substring(preview.indexOf(',') + 1),
                                        android.util.Base64.DEFAULT)));
            } catch (java.io.IOException | IllegalArgumentException invalid) {
                desc(info, "缩略图不可用");
            }
        }
        desc(info, data.isNull("objects") ? "未报告零件数量" : integer(data, "objects") + " 个零件");
        for (JSONObject m : list(data, "materials"))
            desc(
                    info,
                    join(
                            optional(m, "type"),
                            optional(m, "color"),
                            m.isNull("used") ? null : req(m, "used") + " g"));
        JSONObject copy = data.optJSONObject("archive");
        if (copy != null) {
            LinearLayout block = card();
            label(block, "匹配的电脑归档");
            desc(block, req(copy, "name"));
            desc(block, "已核对设备、文件名和大小，未校验机内文件内容。");
            action(
                    block,
                    "预览本机切片",
                    false,
                    () -> preview(job(copy) + "/toolpath", req(copy, "name")));
        }
        notice("KX 机内文件缺少完整刀路和喷嘴信息，请在机身核实并重打。");
    }

    private void render() {
        clear();
        choices.clear();
        printer = null;
        confirm = null;
        submit = null;
        LinearLayout info = card();
        JSONObject detail;
        if (stored) {
            List<JSONObject> plates = list(data, "plates");
            if (plate < 0 || plate >= plates.size()) {
                notice("未找到已切片的盘，请返回机内文件列表重新选择。");
                return;
            }
            detail = plates.get(plate);
            printer = device;
            label(info, req(data, "name"));
            desc(info, printerName(device));
            List<String> labels = new ArrayList<>();
            for (JSONObject p : plates)
                labels.add(
                        join(
                                "第 " + integer(p, "number") + " 盘",
                                p.isNull("layers") ? null : req(p, "layers") + " 层"));
            choice(
                    info,
                    "打印盘",
                    labels.get(plate),
                    () ->
                            choose(
                                    "选择打印盘",
                                    labels,
                                    i -> {
                                        plate = i;
                                        render();
                                    }));
            desc(info, profile(detail));
            action(
                    info,
                    "预览刀路",
                    false,
                    () ->
                            preview(
                                    route(device)
                                            + "/files/"
                                            + Uri.encode(req(data, "ticket"))
                                            + "/toolpath?plate="
                                            + integer(detail, "number"),
                                    req(data, "name")));
        } else {
            detail = job;
            label(info, req(job, "name"));
            desc(info, summary(job));
            for (JSONObject selected : list(job, "selections")) {
                desc(info, req(selected, "name") + " × " + integer(selected, "copies"));
            }
            desc(info, "喷嘴 " + req(job, "nozzle") + " mm");
            JSONObject cfg = job.optJSONObject("settings");
            if (cfg != null)
                desc(
                        info,
                        join(
                                "层高 " + req(cfg, "layer_height") + " mm",
                                "墙 " + req(cfg, "wall_loops") + " 层",
                                "填充 " + req(cfg, "sparse_infill_density") + "%"));
            action(
                    info,
                    "预览 3D 切片",
                    false,
                    () -> preview(job(job) + "/toolpath", req(job, "name")));
        }
        if (!detail.isNull("bed_type"))
            desc(
                    info,
                    join(
                            bed(req(detail, "bed_type")),
                            detail.isNull("first_layer_bed_temp")
                                    ? null
                                    : "首层热床 " + req(detail, "first_layer_bed_temp") + "°C"));
        notice(optional(detail, "warning"));
        if (!stored) {
            if (!job.optBoolean("printable") || !"已切片".equals(job.optString("status"))) {
                notice("此任务不可直接发送，请检查打印历史。");
                return;
            }
            if (optional(data, "warning") != null) {
                notice(req(data, "warning"));
                return;
            }
            List<JSONObject> targets = list(data, "printers");
            if (targets.isEmpty()) {
                notice("当前没有在线的同机型设备。切片已保留在打印历史中。");
                return;
            }
            printer = find(targets, preferred);
            ArrayList<String> names = new ArrayList<>();
            for (JSONObject p : targets)
                names.add(join(printerName(p), stateName(req(p, "availability"))));
            LinearLayout chooseBox = card();
            choice(
                    chooseBox,
                    "目标打印机",
                    printer == null ? "选择同机型设备" : printerName(printer),
                    () ->
                            choose(
                                    "选择打印机",
                                    names,
                                    i -> {
                                        preferred = req(targets.get(i), "id");
                                        render();
                                    }));
            if (printer == null) {
                if (preferred != null) notice("原设备不在线，请另选一台。");
                for (JSONObject target : targets) {
                    LinearLayout item = card();
                    link(
                            item,
                            R.drawable.ic_printer,
                            printerName(target),
                            join(
                                    stateName(req(target, "availability")),
                                    optional(target, "reason")),
                            () -> {
                                preferred = req(target, "id");
                                render();
                            });
                }
                return;
            }
            if (!req(job, "machine").equals(req(printer, "model"))) {
                notice("机型与切片不匹配。");
                return;
            }
        }
        JSONObject options = stored ? detail : printer;
        String reason = optional(options, "reason");
        if (!"ready".equals(optional(options, "availability")) || reason != null) {
            notice(reason == null ? "设备还未确认空闲，请刷新设备。" : reason);
            for (JSONObject slot : list(options, "kx_slots"))
                desc(
                        info,
                        join(
                                optional(slot, "label"),
                                optional(slot, "material"),
                                optional(slot, "color")));
            if (Arrays.asList("occupied", "checking", "attention")
                    .contains(options.optString("availability"))) {
                action(
                        body,
                        options.isNull("manual_check_id") ? "检查盘面" : "检查盘面 / 手动确认清盘",
                        false,
                        this::camera);
            }
            action(body, "重新检查设备", true, this::activated);
            return;
        }
        tools = list(stored ? detail : data, "tools");
        tools.sort(Comparator.comparingInt(t -> integer(t, "id")));
        if (tools.isEmpty()) {
            notice("缺少切片耗材信息，请重新切片。");
            return;
        }
        section(isU1() ? "分配物理喷头" : kx() ? "选择 KX 料槽" : "分配耗材来源");
        for (JSONObject tool : tools) slot(tool, options, detail);
        LinearLayout safety = card();
        action(safety, "检查盘面", false, this::camera);
        desc(safety, kx() ? "请核对 0.4 mm 硬化钢喷嘴和纹理 PEI 板。实际颜色以选择的料槽为准。" : "请在机旁核对实际喷嘴、耗材颜色、料槽及打印板。");
        confirm = check(safety, "已确认文件可信、盘面清空且现场安全");
        footer();
        submit = action(foot, "确认发送并打印", true, this::send);
        confirm.setOnCheckedChangeListener((v, c) -> enable());
        enable();
    }

    private boolean kx() {
        return KX.equals(printer.optString("model"));
    }

    private boolean isU1() {
        return U1.equals(printer.optString("model"));
    }

    private void camera() {
        a.open(new CameraPage(a, printer, tab));
    }

    private String labelFor(JSONObject slot) {
        if (slot.optBoolean("external")) return "外置料架";
        String name =
                isU1()
                        ? "T" + integer(slot, "tool")
                        : kx()
                                ? req(slot, "label")
                                : "AMS "
                                        + (integer(slot, "ams_id") + 1)
                                        + "-"
                                        + (integer(slot, "slot_id") + 1);
        return join(name, req(slot, "material"), optional(slot, "color"));
    }

    private void slot(JSONObject tool, JSONObject options, JSONObject detail) {
        int id = integer(tool, "id");
        String material = req(tool, "material");
        LinearLayout block = card();
        label(block, join("耗材 " + id, material, optional(tool, "color")));
        List<String> titles = new ArrayList<>();
        List<JSONObject> compatible = new ArrayList<>();
        if (!isU1() && !kx() && tools.size() == 1) compatible.add(obj("external", true));
        for (JSONObject s : list(options, isU1() ? "heads" : kx() ? "kx_slots" : "slots")) {
            if (!material.equals(s.optString("material"))) continue;
            if (isU1()) {
                if (!s.optBoolean("ready")) continue;
                if (stored) {
                    String[] sizes = req(detail, "nozzle").split("/");
                    int n = sizes.length == 1 ? 0 : id - 1;
                    if (n < 0
                            || n >= sizes.length
                            || !Double.isFinite(s.optDouble("nozzle"))
                            || !sizes[n].trim().equals(String.valueOf(s.optDouble("nozzle"))))
                        continue;
                }
            } else if (!s.optString("color").matches("#[0-9A-Fa-f]{6}")) continue;
            compatible.add(s);
        }
        if (compatible.isEmpty()) {
            desc(block, "没有已装入 " + material + " 的兼容通道");
            return;
        }
        for (JSONObject s : compatible) titles.add(labelFor(s));
        TextView control =
                action(
                        block,
                        "选择供料位置",
                        false,
                        () ->
                                choose(
                                        "选择 " + material + " 来源",
                                        titles,
                                        n -> {
                                            JSONObject chosen = compatible.get(n);
                                            choices.put(id, chosen);
                                            TextView b =
                                                    (TextView)
                                                            block.getChildAt(
                                                                    block.getChildCount() - 1);
                                            b.setText(labelFor(chosen));
                                            String hex = optional(chosen, "color");
                                            if (hex != null && hex.matches("#[0-9a-fA-F]{6}"))
                                                iconText(
                                                        b,
                                                        R.drawable.ic_box,
                                                        Color.parseColor(hex),
                                                        21,
                                                        false);
                                            else b.setCompoundDrawables(null, null, null, null);
                                            confirm.setChecked(false);
                                            enable();
                                        }));
        control.setContentDescription("耗材 " + id + " 选择供料位置");
    }

    private boolean remap() {
        if (!isU1() || stored) return false;
        for (JSONObject t : tools) {
            JSONObject s = choices.get(integer(t, "id"));
            if (s != null && integer(t, "tool") != integer(s, "tool")) return true;
        }
        return false;
    }

    private void enable() {
        boolean valid = choices.size() == tools.size();
        HashSet<String> used = new HashSet<>();
        for (JSONObject s : choices.values()) if (!used.add(labelFor(s))) valid = false;
        boolean changed = remap();
        if (!valid && choices.size() == tools.size()) a.notifyUser("耗材不能重复占用同一通道");
        confirm.setEnabled(valid && !changed);
        submit.setText(changed ? "按新喷头重新切片" : "确认发送并打印");
        submit.setEnabled(valid && (changed || confirm.isChecked()));
        submit.setAlpha(submit.isEnabled() ? 1f : .43f);
    }

    private void send() {
        if (consumed || !submit.isEnabled()) return;
        JSONArray slots = new JSONArray(), heads = new JSONArray();
        int[] headMap = {-1, -1, -1, -1};
        Set<Integer> assigned = new HashSet<>();
        for (JSONObject t : tools) {
            int id = integer(t, "id");
            JSONObject s = choices.get(id);
            if (s == null) return;
            if (isU1()) {
                int physical = integer(s, "tool");
                if (!assigned.add(physical) || physical < 0 || physical > 3 || id < 1 || id > 4) {
                    a.error("喷头分配无效");
                    return;
                }
                if (stored) headMap[id - 1] = physical;
                else heads.put(physical);
            } else if (!s.optBoolean("external")) {
                slots.put(
                        kx()
                                ? obj(
                                        "id",
                                        id,
                                        "index",
                                        integer(s, "index"),
                                        "color",
                                        req(s, "color"))
                                : obj(
                                        "id",
                                        id,
                                        "ams_id",
                                        integer(s, "ams_id"),
                                        "slot_id",
                                        integer(s, "slot_id"),
                                        "color",
                                        req(s, "color")));
            }
        }
        if (remap()) {
            JSONObject data =
                    obj(
                            "plate",
                            integer(job, "plate"),
                            "slice",
                            true,
                            "u1",
                            true,
                            "tool_map",
                            heads,
                            "bed_type",
                            req(job, "bed_type"));
            if (!job.isNull("preset_id")) put(data, "preset_id", job.opt("preset_id"));
            if (!job.isNull("overrides")) put(data, "overrides", job.opt("overrides"));
            JSONArray picks = new JSONArray();
            for (JSONObject t : list(job, "selections"))
                picks.put(obj("id", req(t, "id"), "copies", integer(t, "copies")));
            if (picks.length() > 0) put(data, "selections", picks);
            else {
                put(data, "object_id", job.opt("object_id"));
                put(data, "copies", integer(job, "copies"));
            }
            Editor.submit(a, api, req(job, "file_id"), data, preferred);
            return;
        }
        if (!confirm.isChecked()) return;
        if (stored && isU1())
            for (int h : headMap) {
                if (h < 0) {
                    h = 0;
                    while (assigned.contains(h)) h++;
                    assigned.add(h);
                }
                heads.put(h);
            }
        String path =
                stored
                        ? route(printer) + "/files/" + Uri.encode(req(data, "ticket")) + "/print"
                        : job(job) + "/print";
        JSONObject payload =
                stored
                        ? obj(
                                "confirm",
                                true,
                                "plate",
                                integer(list(data, "plates").get(plate), "number"),
                                "slots",
                                slots,
                                "tool_map",
                                heads)
                        : obj(
                                "printer_id",
                                req(printer, "id"),
                                "confirm",
                                true,
                                "slots",
                                kx() ? new JSONArray() : slots,
                                "kx_slots",
                                kx() ? slots : new JSONArray());
        confirm(
                "确认开始打印？",
                printerName(printer) + "\n" + req(stored ? entry : job, "name") + "\n确认后会启动真实设备。",
                "开始打印",
                () -> {
                    consumed = true;
                    submit.setEnabled(false);
                    clear();
                    notice("已提交请求，请在历史和机身核实结果，不要重复发送。");
                    action(body, "查看任务历史", false, () -> a.tab(3));
                    a.task(
                            "等待打印机确认",
                            () -> api.post(path, payload),
                            res -> {
                                a.notifyUser(req(res, "message"));
                                a.tab(3);
                            });
                });
    }
}

final class Storage extends Page {
    private final JSONObject p;
    private List<JSONObject> items;
    private String filter = "";
    private int order, limit = 40;
    private LinearLayout rows;

    Storage(MainActivity a, JSONObject p) {
        super(a, "机内文件", 0, false);
        this.p = p;
        tool(R.drawable.ic_refresh_cw, "刷新文件", this::activated);
        tool(
                R.drawable.ic_sliders_horizontal,
                "文件排序",
                () ->
                        choose(
                                "排序",
                                Arrays.asList("最新修改", "最早修改", "文件名"),
                                n -> {
                                    order = n;
                                    render();
                                }));
    }

    @Override
    void activated() {
        loading("正在读取机内文件");
        fetch(
                () -> api.array(route(p) + "/files"),
                files -> {
                    items = list(files);
                    clear();
                    label(body, printerName(p));
                    a.space(body, 10);
                    EditText search = a.field("搜索文件或目录", 1);
                    search.setText(filter);
                    body.addView(search);
                    a.space(body, 12);
                    rows = a.column();
                    body.addView(rows);
                    change(
                            search,
                            s -> {
                                filter = s.toLowerCase(Locale.ROOT);
                                limit = 40;
                                render();
                            });
                    render();
                },
                e -> failed(e, this::activated));
    }

    private void render() {
        if (rows == null) return;
        rows.removeAllViews();
        items.sort(
                (l, r) -> {
                    if (order != 2) {
                        if (l.isNull("modified") != r.isNull("modified"))
                            return l.isNull("modified") ? 1 : -1;
                        if (!l.isNull("modified"))
                            return (order == 0 ? -1 : 1)
                                    * Long.compare(l.optLong("modified"), r.optLong("modified"));
                    }
                    return req(l, "name").compareToIgnoreCase(req(r, "name"));
                });
        int n = 0;
        for (JSONObject f : items) {
            String name = req(f, "name");
            if (!name.toLowerCase(Locale.ROOT).contains(filter)) continue;
            if (++n > limit) continue;
            LinearLayout l = card(rows);
            if (f.optBoolean("list_only")) {
                label(l, name);
                desc(l, "仅目录，需从机身启动");
                continue;
            }
            link(
                    l,
                    R.drawable.ic_file_box,
                    name,
                    f.isNull("size")
                            ? null
                            : android.text.format.Formatter.formatFileSize(a, f.optLong("size")),
                    () -> a.open(new Send(a, p, f, 0)));
        }
        if (n == 0) desc(rows, "未找到可读取的文件");
        if (n > limit)
            action(
                    rows,
                    "继续加载",
                    false,
                    () -> {
                        limit += 40;
                        render();
                    });
    }
}
