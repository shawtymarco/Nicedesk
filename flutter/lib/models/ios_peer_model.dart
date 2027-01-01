import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:path/path.dart' as p;

import '../common.dart';

/// Runs the helper program that makes a USB connected iPad or iPhone reachable as a local peer.
class IosPeerModel {
  IosPeerModel._();
  static final instance = IosPeerModel._();

  /// What the helper is doing, for the button; empty while idle.
  final status = ''.obs;

  Process? _process;
  String _password = '';

  static String get _helper =>
      Platform.environment['NICEDESK_IOS_PEER'] ??
      p.join(p.dirname(Platform.resolvedExecutable), 'ios_peer',
          'ios_peer.exe');

  static bool get isAvailable =>
      Platform.isWindows && File(_helper).existsSync();

  Future<void> connectDevice(BuildContext context) async {
    if (status.isNotEmpty) return;
    status.value = translate('Connecting...');
    try {
      await _stop();
      final address = await _start();
      if (context.mounted) {
        await connect(context, address, password: _password);
      }
    } on _IosPeerError catch (e) {
      msgBoxCommon(
          gFFI.dialogManager,
          'iPad / iPhone',
          SelectionArea(child: Text(translate(e.message))),
          [dialogButton('OK', onPressed: gFFI.dialogManager.dismissAll)]);
    } finally {
      status.value = '';
    }
  }

  Future<String> _start() async {
    final random = Random.secure();
    _password = List.generate(
        32, (_) => random.nextInt(16).toRadixString(16)).join();
    final Process process;
    try {
      // The helper exits when its stdin closes, so it never outlives this app.
      process = await Process.start(_helper, ['--exit-with-parent'],
          environment: {'IOS_PEER_PASSWORD': _password, 'PYTHONUTF8': '1'});
    } on ProcessException catch (e) {
      throw _IosPeerError(e.message);
    }
    _process = process;
    process.stderr
        .transform(const Utf8Decoder(allowMalformed: true))
        .transform(const LineSplitter())
        .listen((line) => debugPrint('ios_peer: $line'));

    final ready = Completer<String>();
    fail(String message) {
      if (!ready.isCompleted) ready.completeError(_IosPeerError(message));
    }

    process.stdout
        .transform(const Utf8Decoder(allowMalformed: true))
        .transform(const LineSplitter())
        .listen((line) {
      final Map<String, dynamic> event;
      try {
        event = json.decode(line);
      } on FormatException {
        debugPrint('ios_peer: $line');
        return;
      }
      switch (event['state']) {
        case 'preparing':
          status.value = translate('ios_peer_preparing_tip');
          break;
        case 'ready':
          if (!ready.isCompleted) ready.complete('127.0.0.1:${event['port']}');
          break;
        case 'error':
          fail(_errorText(event));
          break;
      }
    }, onDone: () => fail('ios_peer_failed_tip'));
    return ready.future;
  }

  Future<void> _stop() async {
    final process = _process;
    _process = null;
    if (process == null) return;
    await process.stdin.close().catchError((_) {});
    await process.exitCode.timeout(const Duration(seconds: 10), onTimeout: () {
      process.kill();
      return -1;
    });
  }

  static String _errorText(Map<String, dynamic> event) {
    switch (event['reason']) {
      case 'no-device':
        return 'ios_peer_no_device_tip';
      case 'ios-too-old':
        return 'ios_peer_too_old_tip';
      case 'developer-mode-off':
        return 'ios_peer_developer_mode_tip';
      default:
        return event['detail'] ?? 'ios_peer_failed_tip';
    }
  }
}

class _IosPeerError implements Exception {
  final String message;
  _IosPeerError(this.message);
}
