// Andruna: the codec list behind the NDK's AMediaCodecStore and
// AMediaCodecInfo (ADR 0198): the decoders of this PC, as the host names
// and describes them (andruna_codec.h), in AOSP's MediaCodecInfo. On
// Android the list comes from the media service.

#include <errno.h>
#include <string.h>

#include <binder/Parcel.h>
#include <media/IMediaCodecList.h>
#include <media/MediaCodecInfo.h>
#include <media/stagefright/MediaCodecConstants.h>
#include <media/stagefright/MediaCodecList.h>

#include <vector>

#include "mediandk_priv.h"

namespace android {

namespace {

// As android.media.MediaCodecInfo says of a codec without a limit of its
// own.
constexpr int32_t kMaxInstances = 32;

// One host codec. MediaCodecInfo is built by stagefright's list writers or
// read from a Parcel; this writes the Parcel.
sp<MediaCodecInfo> describe(int32_t index) {
    struct andruna_codec_info host{};
    host.size = sizeof(host);
    if (andruna_codec_info(index, &host) != 0) return nullptr;
    andruna_media::Bytes caps;
    const int32_t n = andruna_codec_caps(index, nullptr, 0);
    if (n > 0) {
        caps.resize(size_t(n));
        andruna_codec_caps(index, caps.data(), uint32_t(caps.size()));
    }
    Parcel p;
    p.writeInt32(kMaxInstances);
    AString(host.name).writeToParcel(&p);
    AString(host.name).writeToParcel(&p);  // the HAL's name
    AString("default").writeToParcel(&p);  // the owner
    p.writeInt32(int32_t(host.flags));     // MediaCodecInfo's: encoder, software
    p.writeUint32(0x100);                  // the rank of a codec without one
    p.writeInt32(0);                       // aliases
    p.writeInt32(1);                       // media types
    AString(host.mime).writeToParcel(&p);
    const uint32_t profiles = host.profile_count < 16 ? host.profile_count : 16;
    p.writeInt32(int32_t(profiles));
    for (uint32_t i = 0; i < profiles; ++i) {
        p.writeInt32(host.profiles[i][0]);
        p.writeInt32(host.profiles[i][1]);
    }
    const std::vector<int32_t> colors =
            host.video ? std::vector<int32_t>{COLOR_FormatYUV420Flexible,
                                              COLOR_FormatYUV420SemiPlanar,
                                              // No input surface for an encoder yet.
                                              (host.flags & 1) ? COLOR_FormatYUV420Planar
                                                               : COLOR_FormatSurface}
                       : std::vector<int32_t>{};
    p.writeInt32(int32_t(colors.size()));
    for (int32_t c : colors) p.writeInt32(c);
    andruna_mediandk::toMessage(caps)->writeToParcel(&p);
    p.setDataPosition(0);
    return MediaCodecInfo::FromParcel(p);
}

class HostCodecList : public BnMediaCodecList {
public:
    HostCodecList() {
        const int32_t n = andruna_codec_count ? andruna_codec_count() : 0;
        for (int32_t i = 0; i < n; ++i) {
            if (sp<MediaCodecInfo> info = describe(i); info != nullptr) infos_.push_back(info);
        }
    }
    size_t countCodecs() const override { return infos_.size(); }
    sp<MediaCodecInfo> getCodecInfo(size_t index) const override {
        return index < infos_.size() ? infos_[index] : nullptr;
    }
    const sp<AMessage> getGlobalSettings() const override { return new AMessage; }
    ssize_t findCodecByType(const char* type, bool encoder, size_t start) const override {
        for (size_t i = start; i < infos_.size(); ++i) {
            if (infos_[i]->isEncoder() == encoder && infos_[i]->getCapabilitiesFor(type) != nullptr) {
                return ssize_t(i);
            }
        }
        return -ENOENT;
    }
    ssize_t findCodecByName(const char* name) const override {
        for (size_t i = 0; i < infos_.size(); ++i) {
            if (strcmp(infos_[i]->getCodecName(), name) == 0) return ssize_t(i);
        }
        return -ENOENT;
    }

private:
    std::vector<sp<MediaCodecInfo>> infos_;
};

}  // namespace

// static
sp<IMediaCodecList> MediaCodecList::getInstance() {
    static const sp<IMediaCodecList> list = sp<HostCodecList>::make();
    return list;
}

}  // namespace android
