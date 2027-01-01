package com.carriez.flutter_hbb;

interface IShellInput {
    // Reserved by Shizuku: called when the service has to exit.
    void destroy() = 16777114;

    oneway void touch(int action, in float[] xs, in float[] ys) = 1;
    oneway void scroll(float x, float y, float horizontal, float vertical) = 2;
    oneway void key(int action, int keyCode, int metaState) = 3;
    // Lets this app start screen capture without the system asking every time.
    boolean allowScreenCapture(String packageName) = 4;
}
