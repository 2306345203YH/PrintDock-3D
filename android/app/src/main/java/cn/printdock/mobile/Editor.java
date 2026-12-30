package cn.printdock.mobile;

import static cn.printdock.mobile.Data.*;
import static cn.printdock.mobile.Screen.*;

import android.app.AlertDialog;
import android.graphics.*;
import android.net.Uri;
import android.text.InputType;
import android.view.*;
import android.widget.*;

import org.json.*;

import java.util.*;

final class Editor extends Page {
    static final String[][] PARAMS = {
        {"layer_height", "层高", "mm"},
        {"wall_loops", "墙层数", "层"},
        {"sparse_infill_density", "填充密度", "%"},
        {"nozzle_temperature", "常规层喷嘴温度", "°C"},
        {"filament_flow_ratio", "流量比例", ""},
        {"filament_max_volumetric_speed", "最大体积流量", "mm³/s"}
    };
    private final JSONObject file;
    private final List<JSONObject> plates;
    private final LinkedHashMap<String, Integer> counts = new LinkedHashMap<>();
    private final LinkedHashMap<String, TextView> steps = new LinkedHashMap<>();
    private final List<String> beds = new ArrayList<>();
    private String machine, printer, board;
    private JSONObject preset, overrides = obj();
    private int plate;
    private TextView quantity, make;
    private LinearLayout parts;
    private PartMap map;
    private boolean custom;

    Editor(MainActivity a, JSONObject file) {
        this(a, file, null);
    }

    Editor(MainActivity a, JSONObject file, JSONObject from) {
        super(a, "准备打印", 1, false);
        this.file = file;
        plates = list(file, "plates");
        tool(R.drawable.ic_download, "下载工程", () -> export(file(file) + "/download"));
        if (!file.optBoolean("editable") || plates.isEmpty()) {
            LinearLayout l = card();
            label(l, req(file, "name"));
            desc(l, profile(file));
            desc(l, "缺少可编辑的模型或参数，请下载后使用切片软件检查。");
            return;
        }
        JSONArray b = a.library.optJSONArray("u1_beds");
        if (b != null) for (int i = 0; i < b.length(); i++) beds.add(b.optString(i));
        if (!beds.isEmpty()) board = beds.get(0);
        machine = req(file, "machine");
        if (U1.equals(machine) && beds.contains(optional(file, "bed_type")))
            board = req(file, "bed_type");
        for (int i = 0; i < plates.size(); i++)
            if (!list(plates.get(i), "objects").isEmpty()) {
                plate = i;
                break;
            }
        if (from != null) {
            int number = integer(from, "plate");
            if (number > 0 && number <= plates.size()) plate = number - 1;
            for (JSONObject item : list(from, "selections"))
                counts.put(req(item, "id"), integer(item, "copies"));
            if (counts.isEmpty() && !from.isNull("object_id"))
                counts.put(req(from, "object_id"), integer(from, "copies"));
            custom = !counts.isEmpty();
            machine = req(from, "machine");
            if (beds.contains(optional(from, "bed_type"))) board = req(from, "bed_type");
            preset = find(list(a.library, "presets"), optional(from, "preset_id"));
            if (from.optJSONObject("overrides") != null)
                overrides = from.optJSONObject("overrides");
        }
        render();
    }

    private List<String> machines() {
        LinkedHashSet<String> out = new LinkedHashSet<>();
        out.add(req(file, "machine"));
        if (a.library.optBoolean("u1_slicer")) out.add(U1);
        if (a.library.optBoolean("kx_slicer")) out.add(KX);
        JSONArray supported = a.library.optJSONArray("bambu_targets");
        if (a.library.optBoolean("studio") && supported != null)
            for (int i = 0; i < supported.length(); i++) out.add(supported.optString(i));
        return new ArrayList<>(out);
    }

    private void chooseDevice() {
        a.task(
                "读取在线设备",
                api::dashboard,
                d -> {
                    a.dashboard = d;
                    ArrayList<String> labels = new ArrayList<>();
                    ArrayList<JSONObject> available = new ArrayList<>();
                    labels.add("仅切片，稍后选机");
                    for (JSONObject p : list(d, "printers"))
                        if (online(p)) {
                            String model = optional(p, "model");
                            labels.add(
                                    printerName(p)
                                            + "\n"
                                            + join(
                                                    model,
                                                    machines().contains(model)
                                                            ? stateName(status(p))
                                                            : "仅支持原机型工程"));
                            available.add(p);
                        }
                    choose(
                            "在线打印机",
                            labels,
                            index -> {
                                if (index == 0) {
                                    printer = null;
                                    render();
                                    return;
                                }
                                JSONObject selected = available.get(index - 1);
                                if (!machines().contains(optional(selected, "model"))) {
                                    a.error("此设备需要与机型匹配的工程。");
                                    return;
                                }
                                setMachine(req(selected, "model"), req(selected, "id"));
                            });
                });
    }

    private void setMachine(String model, String id) {
        if (!machine.equals(model)) {
            machine = model;
            preset = null;
            overrides = obj();
        }
        printer = id;
        render();
    }

    private boolean cross() {
        return !machine.equals(req(file, "machine"));
    }

    private void render() {
        int y = scroll.getScrollY();
        clear();
        map = null;
        LinearLayout headline = card();
        label(headline, req(file, "name"));
        desc(headline, profile(file));
        if ("mesh".equals(file.optString("source")))
            desc(headline, "裸模型已按 A1、0.4 mm 喷嘴、PLA、纹理 PEI 板建立初始工程。");
        notice(optional(file, "warning"));
        LinearLayout target = card();
        JSONObject p = find(list(a.dashboard, "printers"), printer);
        choice(target, "目标设备", p != null ? printerName(p) : "先切片，稍后选机", this::chooseDevice);
        if (p != null) desc(target, join(stateName(status(p)), optional(p, "availability_reason")));
        choice(
                target,
                "切片机型",
                machine,
                () -> {
                    List<String> models = machines();
                    choose("切片机型", models, i -> setMachine(models.get(i), null));
                });
        if (U1.equals(machine) && board != null) {
            choice(
                    target,
                    "U1 打印板",
                    bed(board),
                    () -> {
                        List<String> names = new ArrayList<>();
                        for (String x : beds) names.add(bed(x));
                        choose(
                                "按实际装板选择",
                                names,
                                i -> {
                                    board = beds.get(i);
                                    render();
                                });
                    });
        } else if (KX.equals(machine)) desc(target, "KX 使用 0.4 mm 硬化钢喷嘴和纹理 PEI 板。");
        else if (cross()) desc(target, "将按目标机型的 0.4 mm 喷嘴和纹理 PEI 板重新排盘，限单耗材 PLA 或 PETG。");
        JSONObject selected = plates.get(plate);
        LinearLayout picking = card();
        ArrayList<String> names = new ArrayList<>();
        for (JSONObject item : plates)
            names.add(
                    join(
                            "第 " + integer(item, "number") + " 盘",
                            optional(item, "name"),
                            list(item, "objects").size() + " 项"));
        choice(
                picking,
                "打印盘",
                names.get(plate),
                () ->
                        choose(
                                "选择打印盘",
                                names,
                                i -> {
                                    if (i == plate) return;
                                    plate = i;
                                    custom = false;
                                    counts.clear();
                                    render();
                                }));
        if (!list(selected, "objects").isEmpty()) {
            a.space(picking, 10);
            map = new PartMap(a);
            picking.addView(map, FILL, dp(195));
            String base = file(file) + "/plates/" + integer(selected, "number");
            map.load(api, base, selected, id -> setCount(id, counts.containsKey(id) ? 0 : 1));
            desc(picking, "有点选图时可直接点零件。清单中的数量为新盘最终件数。");
        }
        LinearLayout modes = a.row();
        a.space(picking, 8);
        picking.addView(modes);
        a.grow(
                modes,
                btn(
                        "整盘原排布",
                        !custom,
                        () -> {
                            if (custom) {
                                custom = false;
                                counts.clear();
                                render();
                            }
                        }));
        gap(modes, 8);
        a.grow(
                modes,
                btn(
                        "选件新盘",
                        custom,
                        () -> {
                            if (!custom) {
                                custom = true;
                                render();
                            }
                        }));
        quantity = small("");
        a.space(picking, 8);
        picking.addView(quantity);
        parts = a.column();
        picking.addView(parts);
        steps.clear();
        for (JSONObject item : list(selected, "objects")) {
            step(item, false);
            for (JSONObject sub : list(item, "parts")) step(sub, true);
        }
        LinearLayout options = card();
        if (!cross()) {
            choice(
                    options,
                    "切片预设",
                    preset == null ? "使用工程原参数" : req(preset, "name"),
                    this::presets);
        }
        link(options, R.drawable.ic_sliders_horizontal, "本次微调", tuning(), this::adjust);
        if (!cross())
            link(
                    options,
                    R.drawable.ic_save,
                    preset == null ? "另存为预设" : "保存或更新预设",
                    null,
                    this::savePreset);
        if (!cross() && !U1.equals(machine) && !KX.equals(machine))
            action(options, "只生成工程", false, () -> build(false));
        footer();
        make = action(foot, "切片并选机", true, () -> build(true));
        sync();
        scroll.post(() -> scroll.scrollTo(0, y));
    }

    private void step(JSONObject entry, boolean child) {
        String id = req(entry, "id");
        LinearLayout row = a.row();
        row.setPadding(child ? dp(15) : 0, dp(4), 0, dp(4));
        TextView name = text(req(entry, "name"), child ? 13 : 14, child ? MUTED : INK, !child);
        name.setMaxLines(3);
        name.setGravity(Gravity.CENTER_VERTICAL);
        name.setEllipsize(android.text.TextUtils.TruncateAt.END);
        a.clickable(name, WHITE, 0, 8, v -> setCount(id, counts.containsKey(id) ? 0 : 1));
        a.grow(row, name);
        row.addView(
                icon(
                        R.drawable.ic_minus,
                        "减少 " + name.getText(),
                        MUTED,
                        () -> setCount(id, counts.getOrDefault(id, 0) - 1)));
        TextView n = btn("0", false, () -> number(id, name.getText().toString()));
        steps.put(id, n);
        row.addView(n, dp(48), dp(46));
        row.addView(
                icon(
                        R.drawable.ic_plus,
                        "增加 " + name.getText(),
                        BLUE,
                        () -> setCount(id, counts.getOrDefault(id, 0) + 1)));
        parts.addView(row);
    }

    private void number(String id, String name) {
        LinearLayout panel = a.column();
        pad(panel, 20, 8);
        EditText n = a.field("0 至 50", InputType.TYPE_CLASS_NUMBER);
        n.setText(String.valueOf(counts.getOrDefault(id, 0)));
        n.setSelectAllOnFocus(true);
        panel.addView(n);
        new AlertDialog.Builder(a)
                .setTitle(name)
                .setView(panel)
                .setNegativeButton("取消", null)
                .setPositiveButton(
                        "确定",
                        (d, i) -> {
                            if (!value(n).matches("[0-9]{1,2}")) {
                                a.notifyUser("请输入 0 至 50");
                                return;
                            }
                            setCount(id, Integer.parseInt(value(n)));
                        })
                .show();
    }

    private void setCount(String id, int n) {
        if (!steps.containsKey(id) || n < 0) return;
        Map<String, Integer> proposed = new LinkedHashMap<>(counts);
        if (n == 0) proposed.remove(id);
        else {
            if (id.contains(":")) proposed.remove(id.split(":")[0]);
            else proposed.keySet().removeIf(k -> k.startsWith(id + ":"));
            proposed.put(id, n);
        }
        if (proposed.values().stream().mapToInt(Integer::intValue).sum() > 50) {
            a.notifyUser("一盘最多 50 件");
            return;
        }
        counts.clear();
        counts.putAll(proposed);
        if (!custom) {
            custom = true;
            render();
        } else sync();
    }

    private void sync() {
        int total = counts.values().stream().mapToInt(Integer::intValue).sum();
        quantity.setText(
                custom
                        ? "已选 "
                                + counts.size()
                                + " 项  ·  共 "
                                + total
                                + " 件"
                                + (counts.keySet().stream().anyMatch(k -> k.contains(":"))
                                        ? "  ·  请复核支撑"
                                        : "")
                        : "保留原盘，点加号可创建新盘");
        for (Map.Entry<String, TextView> item : steps.entrySet()) {
            int n = counts.getOrDefault(item.getKey(), 0);
            item.getValue().setText(String.format(Locale.ROOT, "%d", n));
            item.getValue().setTextColor(n == 0 ? MUTED : BLUE);
        }
        if (map != null) map.select(counts.keySet());
        boolean enabled =
                !steps.isEmpty() && (!custom || total > 0) && machines().contains(machine);
        make.setText(custom ? "新盘切片  ·  " + total + " 件" : "整盘切片并选机");
        make.setEnabled(enabled);
        make.setAlpha(enabled ? 1f : .45f);
    }

    private void presets() {
        List<JSONObject> presets = new ArrayList<>();
        List<String> labels = new ArrayList<>();
        labels.add("使用工程原参数");
        for (JSONObject p : list(a.library, "presets")) {
            if (!machine.equals(p.optString("machine"))
                    || !req(file, "nozzle").equals(p.optString("nozzle"))) continue;
            JSONObject cfg = p.optJSONObject("settings");
            if (!Objects.equals(optional(file, "material"), optional(p, "material"))
                    && (!cfg.isNull("nozzle_temperature")
                            || !cfg.isNull("filament_flow_ratio")
                            || !cfg.isNull("filament_max_volumetric_speed"))) continue;
            presets.add(p);
            labels.add(req(p, "name"));
        }
        choose(
                "兼容的预设",
                labels,
                i -> {
                    preset = i == 0 ? null : presets.get(i - 1);
                    overrides = obj();
                    render();
                });
    }

    private String setting(int i) {
        String key = PARAMS[i][0];
        if (!overrides.isNull(key)) return req(overrides, key);
        if (preset != null && !preset.optJSONObject("settings").isNull(key))
            return req(preset.optJSONObject("settings"), key);
        return cross() ? null : optional(file.optJSONObject("settings"), key);
    }

    private String tuning() {
        List<String> lines = new ArrayList<>();
        for (int i = 0; i < 3; i++) {
            String s = setting(i);
            if (s != null) lines.add(PARAMS[i][1] + " " + s + PARAMS[i][2]);
        }
        return lines.isEmpty() ? "层高、墙层数、填充、温度和流量" : String.join("  ·  ", lines);
    }

    private void adjust() {
        LinearLayout panel = a.column();
        pad(panel, 22, 12);
        ScrollView sheet = new ScrollView(a);
        sheet.addView(panel);
        EditText[] fields = new EditText[PARAMS.length];
        for (int i = 0; i < fields.length; i++) {
            String[] p = PARAMS[i];
            String hint = setting(i);
            fields[i] =
                    input(
                            panel,
                            p[1] + "  " + p[2],
                            hint == null ? "沿用目标配置" : hint,
                            InputType.TYPE_CLASS_NUMBER | InputType.TYPE_NUMBER_FLAG_DECIMAL);
            if (!overrides.isNull(p[0])) fields[i].setText(req(overrides, p[0]));
        }
        desc(panel, "留空沿用原配置。耗材参数只修改第一种耗材。");
        AlertDialog dialog =
                new AlertDialog.Builder(a)
                        .setTitle("本次微调")
                        .setView(sheet)
                        .setNegativeButton("取消", null)
                        .setPositiveButton("应用", null)
                        .setNeutralButton(
                                "清除微调",
                                (d, i) -> {
                                    overrides = obj();
                                    render();
                                })
                        .show();
        dialog.getButton(-1)
                .setOnClickListener(
                        v -> {
                            JSONObject next = obj();
                            double[] min = {.04, 1, 0, 150, .8, 1},
                                    max = {.6, 20, 100, 320, 1.2, 60};
                            for (int i = 0; i < fields.length; i++) {
                                String raw = value(fields[i]);
                                if (raw.isEmpty()) continue;
                                double n;
                                try {
                                    n = Double.parseDouble(raw);
                                } catch (NumberFormatException bad) {
                                    fields[i].setError("请输入数字");
                                    return;
                                }
                                if (!Double.isFinite(n)
                                        || n < min[i]
                                        || n > max[i]
                                        || ((i >= 1 && i <= 3) && n != Math.rint(n))) {
                                    fields[i].setError(
                                            "范围 "
                                                    + min[i]
                                                    + " – "
                                                    + max[i]
                                                    + ((i >= 1 && i <= 3) ? "，仅整数" : ""));
                                    return;
                                }
                                put(next, PARAMS[i][0], n);
                            }
                            overrides = next;
                            dialog.dismiss();
                            render();
                        });
    }

    private void savePreset() {
        LinearLayout panel = a.column();
        pad(panel, 22, 12);
        EditText name = input(panel, "预设名称", "例如 PLA 精细层", InputType.TYPE_CLASS_TEXT);
        if (preset != null) name.setText(req(preset, "name"));
        desc(panel, "当前六项工艺与第一种耗材参数将保存到电脑。");
        AlertDialog.Builder dialog =
                new AlertDialog.Builder(a)
                        .setTitle("保存预设")
                        .setView(panel)
                        .setPositiveButton("另存为新预设", (d, i) -> save(value(name), false))
                        .setNegativeButton("取消", null);
        if (preset != null) dialog.setNeutralButton("更新所选预设", (d, i) -> save(value(name), true));
        dialog.show();
    }

    private void save(String name, boolean update) {
        if (name.isEmpty()) {
            a.notifyUser("请填写名称");
            return;
        }
        JSONObject cfg = obj();
        for (int i = 0; i < PARAMS.length; i++)
            if (setting(i) != null) put(cfg, PARAMS[i][0], Double.parseDouble(setting(i)));
        String path = "/api/library/presets" + (update ? "/" + Uri.encode(req(preset, "id")) : "");
        a.task(
                "保存预设",
                () -> {
                    JSONObject saved =
                            api.call(
                                    path,
                                    update ? "PUT" : "POST",
                                    obj("file_id", req(file, "id"), "name", name, "settings", cfg));
                    a.library = api.library();
                    return saved;
                },
                saved -> {
                    preset = saved;
                    overrides = obj();
                    render();
                });
    }

    private void build(boolean slice) {
        if (custom && counts.isEmpty()) {
            a.error("请选择零件及份数");
            return;
        }
        if (!steps.keySet().containsAll(counts.keySet())) {
            a.error("原零件已变化，请重新选择");
            return;
        }
        JSONObject data =
                obj(
                        "plate",
                        integer(plates.get(plate), "number"),
                        "slice",
                        slice,
                        "u1",
                        U1.equals(machine),
                        "kx",
                        KX.equals(machine));
        if (custom) {
            JSONArray picks = new JSONArray();
            counts.forEach((id, n) -> picks.put(obj("id", id, "copies", n)));
            put(data, "selections", picks);
        } else put(data, "copies", 1);
        if (U1.equals(machine)) put(data, "bed_type", board);
        else if (cross() && !KX.equals(machine)) put(data, "bambu_target", machine);
        if (!cross() && preset != null) put(data, "preset_id", req(preset, "id"));
        if (overrides.length() > 0) put(data, "overrides", overrides);
        submit(a, api, req(file, "id"), data, printer);
    }

    static void submit(MainActivity a, Dock api, String source, JSONObject data, String preferred) {
        a.task(
                data.optBoolean("slice") ? "电脑正在切片，尚未发送打印" : "正在生成新工程",
                () -> {
                    JSONObject created =
                            api.post("/api/library/files/" + Uri.encode(source) + "/build", data);
                    a.library = api.library();
                    JSONObject item = find(list(a.library, "jobs"), req(created, "id"));
                    if (item == null) throw new Files.Problem("未查到新任务，请刷新打印历史");
                    return item;
                },
                job -> {
                    if (job.optBoolean("sliced") && job.optBoolean("printable"))
                        a.open(new Send(a, job, preferred));
                    else a.open(new JobPage(a, job, 1));
                });
    }
}
