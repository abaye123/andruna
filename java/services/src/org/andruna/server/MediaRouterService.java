package org.andruna.server;

import android.content.res.Resources;
import android.media.AudioDeviceAttributes;
import android.media.AudioSystem;
import android.media.IMediaRouter2;
import android.media.IMediaRouterClient;
import android.media.IMediaRouterService;
import android.media.MediaRoute2Info;
import android.media.MediaRouterClientState;
import android.media.RoutingSessionInfo;
import android.os.Parcel;
import android.os.RemoteCallbackList;
import android.os.RemoteException;

import com.android.internal.R;

import org.andruna.server.gen.UnsupportedIMediaRouterService;

import java.util.List;

/**
 * {@code media_router} (ADR 0139): a device with no remote routes (no
 * Chromecast, no Wi-Fi displays, no Bluetooth audio routes reported here):
 * MediaRouter has its default route, the PC's own audio and display, and
 * nothing to discover. Clients register; their state has no routes;
 * discovery requests and route selections are accepted and change nothing.
 *
 * <p>MediaRouter2 sees the same device: one system route, Android's default
 * route, which is Windows' default output with the media volume, and the
 * system session that plays to it. A router hears when that volume changes;
 * a change of the default output reaches it with the next volume change or
 * when it registers again (docs/plan/quality-debt.md).
 *
 * <p>Implemented: registerClientAsUser, unregisterClient, getState,
 * setDiscoveryRequest, isPlaybackActive, setSelectedRoute,
 * requestSetVolume, requestUpdateVolume, registerClientGroupId; for
 * MediaRouter2 getSystemRoutes, getSystemSessionInfo, registerRouter2 and
 * unregisterRouter2. Other methods: Android's unsupported path.
 */
public final class MediaRouterService extends UnsupportedIMediaRouterService {
    public static final String NAME = "media_router";

    /** The provider id Android's own system routes have. */
    private static final String PROVIDER =
            "com.android.server.media/.SystemMediaRoute2Provider";
    private static final String SESSION = "SYSTEM_SESSION";

    private final AudioService mAudio;
    private final Coverage mCoverage;
    private final RemoteCallbackList<IMediaRouter2> mRouters = new RemoteCallbackList<>();

    public MediaRouterService(AudioService audio) {
        mAudio = audio;
        audio.setMusicVolumeListener(this::volumeChanged);
        mCoverage = new Coverage(NAME, getClass(), IMediaRouterService.Stub.class);
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    /** Windows' default output as Android's default route (DeviceRouteController). */
    private MediaRoute2Info route() {
        AudioDeviceAttributes d = AudioService.defaultDevice(false);
        int type = d != null ? d.getType() : MediaRoute2Info.TYPE_BUILTIN_SPEAKER;
        int name;
        switch (type) {
            case MediaRoute2Info.TYPE_WIRED_HEADSET:
            case MediaRoute2Info.TYPE_WIRED_HEADPHONES:
                name = R.string.default_audio_route_name_headphones;
                break;
            case MediaRoute2Info.TYPE_HDMI:
                name = R.string.default_audio_route_name_external_device;
                break;
            case MediaRoute2Info.TYPE_USB_DEVICE:
            case MediaRoute2Info.TYPE_USB_HEADSET:
                name = R.string.default_audio_route_name_usb;
                break;
            default:
                name = R.string.default_audio_route_name;
                break;
        }
        return new MediaRoute2Info.Builder(MediaRoute2Info.ROUTE_ID_DEFAULT,
                Resources.getSystem().getText(name))
                .setProviderId(PROVIDER)
                .setSystemRoute(true)
                .setType(type)
                .addFeature(MediaRoute2Info.FEATURE_LIVE_AUDIO)
                .addFeature(MediaRoute2Info.FEATURE_LOCAL_PLAYBACK)
                .setConnectionState(MediaRoute2Info.CONNECTION_STATE_CONNECTED)
                .setVolumeHandling(MediaRoute2Info.PLAYBACK_VOLUME_VARIABLE)
                .setVolume(mAudio.musicVolume())
                .setVolumeMax(AudioService.MAX_STREAM_VOLUME[AudioSystem.STREAM_MUSIC])
                .build();
    }

    /** Never empty: MediaRouter2 throws when the device has no route. */
    @Override
    public List<MediaRoute2Info> getSystemRoutes(String callerPackageName,
            boolean isProxyRouter) {
        return List.of(route());
    }

    @Override
    public RoutingSessionInfo getSystemSessionInfo() {
        return new RoutingSessionInfo.Builder(SESSION, "")
                .setProviderId(PROVIDER)
                .setSystemSession(true)
                .addSelectedRoute(MediaRoute2Info.ROUTE_ID_DEFAULT)
                .build();
    }

    @Override
    public void registerRouter2(IMediaRouter2 router, String packageName)
            throws RemoteException {
        mRouters.register(router);
        router.notifyRouterRegistered(List.of(route()), getSystemSessionInfo());
    }

    @Override
    public void unregisterRouter2(IMediaRouter2 router) {
        mRouters.unregister(router);
    }

    /**
     * From the volume's watch and from calls that set it, which may overlap:
     * a RemoteCallbackList throws when a broadcast starts during another.
     */
    private synchronized void volumeChanged() {
        List<MediaRoute2Info> routes = List.of(route());
        mRouters.broadcast(r -> {
            try {
                r.notifyRoutesUpdated(routes);
            } catch (RemoteException e) {
                // Its process is gone; the list drops it.
            }
        });
    }

    @Override
    public void registerClientAsUser(IMediaRouterClient client, String packageName, int userId) {
    }

    @Override
    public void unregisterClient(IMediaRouterClient client) {
    }

    @Override
    public MediaRouterClientState getState(IMediaRouterClient client) {
        return new MediaRouterClientState();
    }

    @Override
    public void setDiscoveryRequest(IMediaRouterClient client, int routeTypes,
            boolean activeScan) {
    }

    @Override
    public boolean isPlaybackActive(IMediaRouterClient client) {
        return false;
    }

    @Override
    public void setSelectedRoute(IMediaRouterClient client, String routeId, boolean explicit) {
    }

    @Override
    public void requestSetVolume(IMediaRouterClient client, String routeId, int volume) {
    }

    @Override
    public void requestUpdateVolume(IMediaRouterClient client, String routeId, int direction) {
    }

    @Override
    public void registerClientGroupId(IMediaRouterClient client, String groupId) {
    }
}
