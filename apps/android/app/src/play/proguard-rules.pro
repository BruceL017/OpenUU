# JNI looks up the bridge by name and calls these methods on the client listener.
# Let R8 remove unused native declarations and the entire standalone host stack.
-keep,allowshrinking class ren.onekb.openuu.OpenUUNativeBridge { native <methods>; }
-keepclassmembers class ren.onekb.openuu.OpenUUViewModel {
    public void onControl(java.lang.String);
    public void onVideo(int,int,int,long,int,int,byte[]);
    public void onAudio(int,int,int,int,long,byte[]);
    public void onStatus(java.lang.String);
    public void onProbeResult(java.lang.String);
}
-keep,includedescriptorclasses class org.rustls.platformverifier.** { *; }
