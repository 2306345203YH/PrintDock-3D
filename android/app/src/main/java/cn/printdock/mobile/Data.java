package cn.printdock.mobile;

import android.net.Uri;

import org.json.*;

import java.time.*;
import java.time.format.DateTimeFormatter;
import java.util.*;

final class Data {
    static final String KX = "Anycubic Kobra X", U1 = "Snapmaker U1";

    static JSONObject obj(Object... pairs) {
        JSONObject result = new JSONObject();
        try {
            for (int i = 0; i < pairs.length; i += 2)
                result.put(
                        (String) pairs[i], pairs[i + 1] == null ? JSONObject.NULL : pairs[i + 1]);
        } catch (JSONException e) {
            throw new IllegalArgumentException("参数格式不正确", e);
        }
        return result;
    }

    static void put(JSONObject o, String k, Object v) {
        try {
            o.put(k, v == null ? JSONObject.NULL : v);
        } catch (JSONException e) {
            throw new IllegalArgumentException("参数格式不正确", e);
        }
    }

    static String req(JSONObject o, String k) {
        String s = optional(o, k);
        if (s == null) throw new IllegalArgumentException("服务未提供有效字段 " + k);
        return s;
    }

    static String optional(JSONObject o, String k) {
        if (o == null || o.isNull(k)) return null;
        String v = o.optString(k).trim();
        return v.isEmpty() ? null : v;
    }

    static int integer(JSONObject o, String k) {
        try {
            return o.getInt(k);
        } catch (JSONException e) {
            throw new IllegalArgumentException("缺少数字 " + k, e);
        }
    }

    static List<JSONObject> list(JSONObject o, String key) {
        return list(o.optJSONArray(key));
    }

    static List<JSONObject> list(JSONArray a) {
        ArrayList<JSONObject> out = new ArrayList<>();
        if (a != null)
            for (int i = 0; i < a.length(); i++) {
                JSONObject item = a.optJSONObject(i);
                if (item == null) throw new IllegalArgumentException("列表数据格式不正确");
                out.add(item);
            }
        return out;
    }

    static JSONObject find(List<JSONObject> items, String id) {
        for (JSONObject item : items) if (req(item, "id").equals(id)) return item;
        return null;
    }

    static String join(String... values) {
        List<String> items = new ArrayList<>();
        for (String value : values) if (value != null && !value.isEmpty()) items.add(value);
        return String.join("  ·  ", items);
    }

    static String stamp(String iso) {
        if (iso == null) return null;
        try {
            return OffsetDateTime.parse(iso)
                    .atZoneSameInstant(ZoneId.systemDefault())
                    .format(DateTimeFormatter.ofPattern("MM/dd HH:mm", Locale.CHINA));
        } catch (java.time.DateTimeException bad) {
            return iso;
        }
    }

    static String profile(JSONObject f) {
        return join(
                optional(f, "machine"),
                f.isNull("nozzle")
                        ? null
                        : optional(f, "nozzle") == null ? null : req(f, "nozzle") + " mm",
                optional(f, "material"));
    }

    static String summary(JSONObject j) {
        return join(
                optional(j, "machine"),
                j.isNull("plate") ? null : "第 " + integer(j, "plate") + " 盘",
                optional(j, "print_material"),
                j.isNull("seconds") ? null : (int) Math.ceil(j.optDouble("seconds") / 60) + " 分钟",
                j.isNull("grams")
                        ? null
                        : String.format(Locale.ROOT, "%.2f g", j.optDouble("grams")));
    }

    static String route(JSONObject p) {
        return "/api/printers/" + Uri.encode(req(p, "id"));
    }

    static String file(JSONObject f) {
        return "/api/library/files/" + Uri.encode(req(f, "id"));
    }

    static String job(JSONObject j) {
        return "/api/library/jobs/" + Uri.encode(req(j, "id"));
    }

    static String printerName(JSONObject p) {
        return join(req(p, "name"), optional(p, "serial_masked"));
    }

    static boolean online(JSONObject p) {
        return p.optBoolean("online")
                && p.optBoolean("mqtt_connected")
                && !"offline".equals(optional(p, "availability"));
    }

    static String status(JSONObject p) {
        return online(p) ? req(p, "availability") : "offline";
    }

    static String stateName(String code) {
        return switch (code) {
            case "ready" -> "可安排";
            case "busy" -> "任务中";
            case "occupied" -> "待清盘";
            case "checking" -> "检查中";
            case "manual" -> "机身操作";
            case "attention" -> "需确认";
            case "offline" -> "离线";
            case "running" -> "打印中";
            case "pause", "paused" -> "已暂停";
            case "prepare" -> "准备中";
            case "finish" -> "已完成";
            case "idle" -> "空闲";
            case "failed" -> "异常";
            default -> code;
        };
    }

    static String bed(String value) {
        return switch (value) {
            case "Textured PEI Plate" -> "纹理 PEI 钢板";
            case "High Temp Plate" -> "光面 PEI 钢板";
            case "Graphic Effect Plate" -> "图案效果板";
            default -> value;
        };
    }
}
