# Fastwarden on Windows: installer autostart contract

In **Settings → General**, **Start Fastwarden when I sign in to Windows** is off for a Windows account that has no Fastwarden registration. Installation must not create one. Only the user's switch writes the registration; it needs no elevation. Windows may independently suppress registered startup apps in its own startup settings.

| Item | Value |
| --- | --- |
| Registry key | `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run` |
| Value name | `Fastwarden` |
| Value type | `REG_SZ` |
| Value data | `"<absolute path to Fastwarden.exe>" --background` |

`--background` requests tray startup; it does not request or perform a vault unlock. A vault already unlocked in a running agent is not locked by launching Fastwarden. The command carries no account or credential data.

**Uninstall:** In the context of the Windows account that installed Fastwarden, remove only the `Fastwarden` value from the key above before removing the executable. Treat an absent value as success. Do not remove the shared `Run` key or change its other values, `HKEY_LOCAL_MACHINE`, other users' hives, or vault data. If uninstall is brokered by an elevated process or service, resolve the original user context rather than using the broker's `HKEY_CURRENT_USER`.

**Upgrade:** Preserve opt-out; do not create the value when absent. If the executable moves and the value already exists for the install account, update the value to refer to the new executable rather than adding a second entry.

The native Windows test `autostart::tests::current_user_registration_is_opt_in_and_idempotent` exercises the registry sequence under an isolated `HKEY_CURRENT_USER` test key so it cannot change the runner account's actual sign-in behavior. The Windows workspace test job includes it. A real Windows sign-out/sign-in and uninstall test belongs to installer acceptance.
