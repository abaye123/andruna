package com.google.clearsilver.jsilver.data;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** Build tool only: a tree of values; see {@link com.google.clearsilver.jsilver.JSilver}. */
public final class Data {
    private final Map<String, Data> mChildren = new LinkedHashMap<>();
    private String mValue;

    public Data createChild(String path) {
        Data d = this;
        for (String name : path.split("\\.")) {
            d = d.mChildren.computeIfAbsent(name, k -> new Data());
        }
        return d;
    }

    public Data getChild(String path) {
        Data d = this;
        for (String name : path.split("\\.")) {
            d = d.mChildren.get(name);
            if (d == null) {
                return null;
            }
        }
        return d;
    }

    public List<Data> children() {
        return new ArrayList<>(mChildren.values());
    }

    public void setValue(String path, String value) {
        createChild(path).mValue = value;
    }

    public String getValue() {
        return mValue;
    }
}
