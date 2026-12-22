---
title: 匹配与筛选
description: 按域名、URL、路径、通配符、正则表达式、方法、协议、请求头和状态码匹配流量。
navTitle: 匹配与筛选
order: 11
---

# 匹配与筛选

每条规则的第一个字段用于选择需要匹配的流量。匹配范围应尽量精确，只覆盖真正需要处理的请求。

## 常用匹配方式

```text
# 发往某个域名的全部请求
api.example.com host://localhost:3000

# URL 或路径前缀
https://api.example.com/v1/ host://localhost:3000

# 通配符
*.example.com resHeaders://x-environment=local

# 正则表达式
/^https:\/\/api\.example\.com\/v[12]\//i reqHeaders://x-debug=1

# 端口
:8080 reqDelay://100

# 仅匹配这一个 URL，不含子路径
$https://api.example.com/v1/user file:///Users/me/fixtures/user.json
```

- 域名规则同时匹配其子域名。`*.example.com` 匹配任意层级的子域名，但不匹配 `example.com` 本身。
- 路径按前缀匹配，并以路径段为边界：`/v1` 匹配 `/v1` 和 `/v1/users`，不匹配 `/v10`。
- 匹配条件中的查询参数也必须命中：`api.example.com/list?type=1` 匹配 `/list?type=1&page=2`，不匹配 `/list`。

PostGate 支持域名、完整 URL、路径前缀、精确匹配、通配符、正则表达式、不含协议的地址和端口匹配。对于支持取反的规则，可以在匹配条件前加上 `!`，排除对应流量。

## 行内过滤条件

过滤条件会进一步缩小匹配范围，但不会改变规则操作：

```text
api.example.com filter://m:POST reqHeaders://x-write=1
api.example.com filter://p:https resHeaders://strict-transport-security=
api.example.com filter://port:443 reqHeaders://x-tls=1
api.example.com filter://h:content-type=json resDelay://200
api.example.com filter:///\/v2\//i reqHeaders://x-api-version=2
```

可以按请求方法、协议、端口、内容类型、请求头、主机名、客户端 IP、包含或排除条件，以及响应状态码过滤。

`filter://` 会保留符合条件的流量。在值前加 `!` 表示保留其余流量，也可以使用 `excludeFilter://`：

```text
api.example.com filter://!m:OPTIONS reqHeaders://x-debug=1
api.example.com excludeFilter://*/health resDelay://200
```

不同类型的过滤条件必须全部满足；同一条规则包含多个 URL 过滤条件时，命中任意一个即可。

## 规则顺序

规则从上到下生效：先按规则组顺序，再按组内顺序。多条命中的规则设置同一项内容时，以第一条为准，因此应把精确的规则放在宽泛的规则之前：

```text
api.example.com/v1/user file:///Users/me/fixtures/user.json
api.example.com http://127.0.0.1:3000
```

- 响应来源只由一条规则决定。URL 映射、`file`、`mock`、重定向和 `statusCode` 之间互斥。
- 请求头、查询参数、追加内容等可以合并的操作，会应用所有命中的规则；如果两条规则设置了同一个请求头，以第一条为准。

建议将全局请求头和流量控制放在独立规则组中，方便分别启用或停用。
