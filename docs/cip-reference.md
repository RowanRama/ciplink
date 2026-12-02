# CIP reference

The service and class codes of CIP and EtherNet/IP, as named in the Python package (`from ciplink import
Services, ClassCode, ...`). They are mostly useful for [generic messages](generic-messaging.md); the values are the
same in every language.

In Rust the codes the drivers use are in `ciplink::codes`, each with its width on the wire: `codes::command`
(encapsulation commands, `u16`), `codes::encap_status` (`u32`), `codes::item` (common packet format items, `u16`),
`codes::service` (`u8`), `codes::class` (`u16`), `codes::general_status` (`u8`), `codes::extended_status`
(`u16`) and `codes::pccc_status` (the PCCC STS byte, `u8`), plus `codes::STRUCTURE_TYPE` (the type bytes of a
structure, `[0xA0, 0x02]`), for example `codes::service::READ_TAG` or `codes::class::SYMBOL`.

## EtherNet/IP encapsulation commands

::: ciplink.cip.services.EncapsulationCommands
    options: {show_source: true, members: false, show_root_heading: false}

## CIP services and class codes

::: ciplink.cip.services.Services
    options: {show_source: true, members: false, show_root_heading: false}

::: ciplink.cip.object_library.ClassCode
    options: {show_source: true, members: false, show_root_heading: false}

::: ciplink.cip.object_library.CommonClassAttributes
    options: {show_source: true, members: false, show_root_heading: false}

## Identity object

::: ciplink.cip.object_library.IdentityObjectInstanceAttributes
    options: {show_source: true, members: false, show_root_heading: false}

## Connection Manager object

::: ciplink.cip.services.ConnectionManagerServices
    options: {show_source: true, members: false, show_root_heading: false}

::: ciplink.cip.object_library.ConnectionManagerInstances
    options: {show_source: true, members: false, show_root_heading: false}

## File object

::: ciplink.cip.services.FileObjectServices
    options: {show_source: true, members: false, show_root_heading: false}

::: ciplink.cip.object_library.FileObjectClassAttributes
    options: {show_source: true, members: false, show_root_heading: false}

::: ciplink.cip.object_library.FileObjectInstanceAttributes
    options: {show_source: true, members: false, show_root_heading: false}

::: ciplink.cip.object_library.FileObjectInstances
    options: {show_source: true, members: false, show_root_heading: false}
