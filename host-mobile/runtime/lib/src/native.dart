/// 与 `xianhost_core` 的裸绑定。
///
/// 这一层刻意只做签名映射，不做任何逻辑：任何在这里出现的 if/else
/// 都会变成「桌面核心行为」的第二份描述。
library;

import 'dart:ffi';

import 'package:ffi/ffi.dart';

/// ABI v3 的 `host_call` 签名。与 `host-core/src/plugin.rs` 的 `HostCallFn`
/// 与 `host-tauri/src/host_api.rs` 的 `HostCallFn` 必须逐字一致。
typedef NativeHostCall = IntPtr Function(
  Pointer<Void> ctx,
  Pointer<Utf8> method,
  Pointer<Utf8> params,
  Pointer<Uint8> out,
  IntPtr outLen,
);

typedef _RuntimeNewNative = Pointer<Void> Function(Pointer<Void> call, Pointer<Void> ctx);
typedef _RuntimeNew = Pointer<Void> Function(Pointer<Void> call, Pointer<Void> ctx);

typedef _LoadNative = Uint32 Function(
  Pointer<Void> rt,
  Pointer<Utf8> path,
  Pointer<Utf8> dataDir,
  Pointer<Utf8> config,
);
typedef _Load = int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);

typedef _InvokeNative = IntPtr Function(
  Pointer<Void> rt,
  Pointer<Utf8> method,
  Pointer<Utf8> params,
  Pointer<Uint8> out,
  IntPtr outLen,
);
typedef _Invoke = int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Uint8>, int);

typedef _LastErrorNative = IntPtr Function(Pointer<Void> rt, Pointer<Uint8> out, IntPtr outLen);
typedef _LastError = int Function(Pointer<Void>, Pointer<Uint8>, int);

typedef _SetManifestNative = Uint32 Function(
  Pointer<Void> rt,
  Pointer<Utf8> manifest,
  Pointer<Utf8> hostVersion,
);
typedef _SetManifest = int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>);

typedef _InstallNative = IntPtr Function(
  Pointer<Utf8> zip,
  Pointer<Utf8> pluginsRoot,
  Pointer<Uint8> out,
  IntPtr outLen,
);
typedef _Install = int Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Uint8>, int);

typedef _ListNative = IntPtr Function(Pointer<Utf8> pluginsRoot, Pointer<Uint8> out, IntPtr outLen);
typedef _List = int Function(Pointer<Utf8>, Pointer<Uint8>, int);

typedef _RtRootIdNative = Uint32 Function(
  Pointer<Void> rt,
  Pointer<Utf8> pluginsRoot,
  Pointer<Utf8> id,
);
typedef _RtRootId = int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>);

typedef _RootIdNative = IntPtr Function(
  Pointer<Utf8> pluginsRoot,
  Pointer<Utf8> id,
  Pointer<Uint8> out,
  IntPtr outLen,
);
typedef _RootId = int Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Uint8>, int);

typedef _RootIdAllowNative = IntPtr Function(
  Pointer<Utf8> pluginsRoot,
  Pointer<Utf8> id,
  Uint32 allow,
  Pointer<Uint8> out,
  IntPtr outLen,
);
typedef _RootIdAllow = int Function(Pointer<Utf8>, Pointer<Utf8>, int, Pointer<Uint8>, int);

typedef _AbiNative = Uint32 Function(Pointer<Void> rt);
typedef _Abi = int Function(Pointer<Void>);

typedef _Void1Native = Void Function(Pointer<Void> rt);
typedef _Void1 = void Function(Pointer<Void>);

/// 导出面的 Dart 侧镜像。字段名与 Rust 的 `xianhost_*` 一一对应。
class CoreBinding {
  CoreBinding(DynamicLibrary lib)
      : runtimeNew = lib.lookupFunction<_RuntimeNewNative, _RuntimeNew>('xianhost_runtime_new'),
        runtimeFree = lib.lookupFunction<_Void1Native, _Void1>('xianhost_runtime_free'),
        load = lib.lookupFunction<_LoadNative, _Load>('xianhost_load'),
        invoke = lib.lookupFunction<_InvokeNative, _Invoke>('xianhost_invoke'),
        lastError = lib.lookupFunction<_LastErrorNative, _LastError>('xianhost_last_error'),
        abi = lib.lookupFunction<_AbiNative, _Abi>('xianhost_abi'),
        unload = lib.lookupFunction<_Void1Native, _Void1>('xianhost_unload'),
        setManifest =
            lib.lookupFunction<_SetManifestNative, _SetManifest>('xianhost_set_manifest'),
        gate = lib.lookupFunction<_InvokeNative, _Invoke>('xianhost_gate'),
        pluginId = lib.lookupFunction<_LastErrorNative, _LastError>('xianhost_plugin_id'),
        install = lib.lookupFunction<_InstallNative, _Install>('xianhost_install'),
        list = lib.lookupFunction<_ListNative, _List>('xianhost_list'),
        uninstall = lib.lookupFunction<_RootIdNative, _RootId>('xianhost_uninstall'),
        uninstallForce =
            lib.lookupFunction<_RootIdNative, _RootId>('xianhost_uninstall_force'),
        loadInstalled =
            lib.lookupFunction<_RtRootIdNative, _RtRootId>('xianhost_load_installed'),
        cleanup = lib.lookupFunction<_ListNative, _List>('xianhost_cleanup'),
        consent = lib.lookupFunction<_RootIdNative, _RootId>('xianhost_consent'),
        grant = lib.lookupFunction<_RootIdAllowNative, _RootIdAllow>('xianhost_grant'),
        grants = lib.lookupFunction<_ListNative, _List>('xianhost_grants');

  final _RuntimeNew runtimeNew;
  final _Void1 runtimeFree;
  final _Load load;
  final _Invoke invoke;
  final _LastError lastError;
  final _Abi abi;
  final _Void1 unload;
  final _SetManifest setManifest;

  /// 权限闸门。与 `invoke` 同一个缓冲区协议，只是方向不同：
  /// 判定在 Rust 里，Dart 只负责转述结果。
  final _Invoke gate;
  final _LastError pluginId;

  /// 从 zip 安装。不依赖 Runtime —— 安装发生在加载之前。
  final _Install install;

  /// 已安装列表 / 卸载 / 清残留。同样不依赖 Runtime。
  final _List list;
  final _RootId uninstall;

  /// 强制卸载：无视依赖关系。默认那个会拒绝「还有插件依赖它」的（314）。
  final _RootId uninstallForce;

  /// 装载一个已装在磁盘上的插件（读 manifest → 校验 → 查授权 → dlopen）。
  final _RtRootId loadInstalled;
  final _List cleanup;

  /// 用户授权：查状态 / 记录决定 / 列出记录。判定在 Rust（host-core::grant），
  /// Dart 只负责把状态交给界面。
  final _RootId consent;
  final _RootIdAllow grant;
  final _List grants;

  /// 导出面快照：缺一个就在加载期炸，而不是等某条路径走到才发现。
  static const expectedSymbols = <String>[
    'xianhost_runtime_new',
    'xianhost_runtime_free',
    'xianhost_load',
    'xianhost_invoke',
    'xianhost_last_error',
    'xianhost_abi',
    'xianhost_unload',
    'xianhost_set_manifest',
    'xianhost_gate',
    'xianhost_plugin_id',
    'xianhost_install',
    'xianhost_list',
    'xianhost_uninstall',
    'xianhost_uninstall_force',
    'xianhost_load_installed',
    'xianhost_cleanup',
    'xianhost_consent',
    'xianhost_grant',
    'xianhost_grants',
  ];
}
