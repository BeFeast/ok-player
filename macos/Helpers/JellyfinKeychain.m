// Self-signed macOS apps have no team partition. Keep the login Keychain
// client independent of the frequently changing player executable. No CLI
// secrets, external libraries, arbitrary services or interactive ACL prompts.
#import <Foundation/Foundation.h>
#import <Security/Security.h>
#include <unistd.h>

static NSString *verifiedPlayer(void) {
    pid_t parent = getppid();
    if (parent <= 1) return nil;
    NSDictionary *attributes = @{(__bridge NSString *)kSecGuestAttributePid: @(parent)};
    SecCodeRef code = NULL;
    if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attributes,
                                       kSecCSDefaultFlags, &code) != errSecSuccess) return nil;
    NSString *verified = nil;
    for (NSString *identifier in @[@"uk.oklabs.ok-player", @"uk.oklabs.ok-player.unified-preview"]) {
        NSString *rule = [NSString stringWithFormat:
            @"identifier \"%@\" and certificate leaf = H\"%@\"", identifier, @SIGNING_LEAF];
        SecRequirementRef requirement = NULL;
        if (SecRequirementCreateWithString((__bridge CFStringRef)rule, kSecCSDefaultFlags,
                                            &requirement) != errSecSuccess) break;
        OSStatus status = SecCodeCheckValidity(code, kSecCSDefaultFlags, requirement);
        CFRelease(requirement);
        if (status == errSecSuccess) {
            verified = identifier;
            break;
        }
    }
    CFRelease(code);
    return parent == getppid() ? verified : nil;
}

static int run(void) {
    if (SecKeychainSetUserInteractionAllowed(false) != errSecSuccess) return 1;
    NSString *player = verifiedPlayer();
    if (!player) return 1;
    NSData *input = [[NSFileHandle fileHandleWithStandardInput] readDataOfLength:65537];
    if (!input.length || input.length > 65536) return 1;
    NSDictionary *request = [NSJSONSerialization JSONObjectWithData:input options:0 error:NULL];
    if (![request isKindOfClass:NSDictionary.class]) return 1;
    NSString *profile = request[@"profile"];
    NSString *account = request[@"account"];
    if (![profile isKindOfClass:NSString.class] || profile.length != 64 ||
        [profile rangeOfCharacterFromSet:[[NSCharacterSet characterSetWithCharactersInString:
            @"0123456789abcdef"] invertedSet]].location != NSNotFound ||
        ![account isKindOfClass:NSString.class] || ![[NSUUID alloc] initWithUUIDString:account]) return 1;
    NSString *service = [NSString stringWithFormat:@"%@.jellyfin.v1.%@", player, profile];
    NSMutableDictionary *query = [@{
        (__bridge NSString *)kSecClass: (__bridge NSString *)kSecClassGenericPassword,
        (__bridge NSString *)kSecAttrService: service,
        (__bridge NSString *)kSecAttrAccount: account
    } mutableCopy];
    OSStatus status;
    if ([@"read" isEqual:request[@"operation"]]) {
        query[(__bridge NSString *)kSecReturnData] = @YES;
        query[(__bridge NSString *)kSecMatchLimit] = (__bridge NSString *)kSecMatchLimitOne;
        CFTypeRef result = NULL;
        status = SecItemCopyMatching((__bridge CFDictionaryRef)query, &result);
        if (status == errSecSuccess) {
            NSData *data = CFBridgingRelease(result);
            if (![data isKindOfClass:NSData.class] || !data.length || data.length > 32768) return 1;
            [[NSFileHandle fileHandleWithStandardOutput] writeData:data];
        }
    } else if ([@"save" isEqual:request[@"operation"]]) {
        if (![request[@"data"] isKindOfClass:NSString.class]) return 1;
        NSData *data = [[NSData alloc] initWithBase64EncodedString:request[@"data"] options:0];
        if (!data.length || data.length > 32768) return 1;
        query[(__bridge NSString *)kSecAttrLabel] = @"OK Player · Jellyfin";
        query[(__bridge NSString *)kSecValueData] = data;
        status = SecItemAdd((__bridge CFDictionaryRef)query, NULL);
    } else if ([@"delete" isEqual:request[@"operation"]]) {
        status = SecItemDelete((__bridge CFDictionaryRef)query);
    } else return 1;
    if (status == errSecItemNotFound) return 3;
    if (status == errSecInteractionNotAllowed) return 4;
    if (status == errSecAuthFailed) return 5;
    return status == errSecSuccess ? 0 : 1;
}

int main(void) {
    @autoreleasepool {
        @try { return run(); }
        @catch (NSException *exception) { return 1; }
    }
}
