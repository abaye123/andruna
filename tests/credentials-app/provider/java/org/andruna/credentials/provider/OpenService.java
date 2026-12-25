package org.andruna.credentials.provider;

/** The provider without the permission a provider's service has to demand. */
public final class OpenService extends ProviderService {
    @Override
    String name() {
        return "open";
    }
}
