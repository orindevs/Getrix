#!/usr/bin/env python3
"""Build the unsigned Getrix .shortcut plist.

Usage: build_shortcut.py <token-file> <output.shortcut>
The output is an UNSIGNED XML plist with a .shortcut extension (the form
macOS `shortcuts sign` accepts). It will NOT import on iOS until signed:
  shortcuts sign --mode anyone --input Getrix-unsigned.shortcut --output Getrix.shortcut
"""
import plistlib, sys, uuid

WORKER = "https://getrix-shortcut.qashidevil-uae.workers.dev"
OBJ = "\uFFFC"  # object replacement char marking a variable in token strings

def U(): return str(uuid.uuid4()).upper()

def token_string(text, attachments=None):
    return {"Value": {"string": text, "attachmentsByRange": attachments or {}},
            "WFSerializationType": "WFTextTokenString"}

def attachment(att):
    return {"Value": att, "WFSerializationType": "WFTextTokenAttachment"}

def action_output(uid, name):
    return {"OutputUUID": uid, "OutputName": name, "Type": "ActionOutput"}

def var_text(att):
    """Text token string containing exactly one variable."""
    return token_string(OBJ, {"{0, 1}": att})

def dict_field(items):
    """items: list of (key, token_string_value)"""
    return {"Value": {"WFDictionaryFieldValueItems": [
        {"WFItemType": 0, "WFKey": token_string(k), "WFValue": v} for k, v in items]},
        "WFSerializationType": "WFDictionaryFieldValue"}

def set_var(name, uid, output_name):
    # WFInput is REQUIRED: without it Set Variable stores nothing
    # (2026-12-23 bug: Download Link/Error empty -> blank Getrix alert).
    return act("is.workflow.actions.setvariable", {
        "WFVariableName": name,
        "WFInput": attachment(action_output(uid, output_name)),
    })

def named(name):
    return {"Type": "Variable", "VariableName": name}

def act(identifier, params):
    return {"WFWorkflowActionIdentifier": identifier,
            "WFWorkflowActionParameters": params}

def build(token):
    extract_id, dict_id, error_id, group_id, menu_id = U(), U(), U(), U(), U()
    download_id, file_id, url_id, link_id = U(), U(), U(), U()
    download_best_id, download_1080_id, download_720_id = U(), U(), U()
    download_480_id, download_audio_id, audio_error_id = U(), U(), U()
    shortcut_input = {"Type": "ExtensionInput"}

    actions = [
        act("is.workflow.actions.comment",
            {"WFCommentActionText":
             "Getrix: share a TikTok / Instagram / X / Pinterest link here. "
             "It downloads the video and saves it to Photos. "
             "Made in Love with Pineapple"}),
        # POST /extract {url: Shortcut Input} with token header
        act("is.workflow.actions.downloadurl", {
            "WFURL": WORKER + "/extract",
            "WFHTTPMethod": "POST",
            "WFHTTPBodyType": "JSON",
            "WFJSONValues": dict_field([("url", var_text(shortcut_input))]),
            "WFHTTPHeaders": dict_field([
                ("Content-Type", token_string("application/json")),
                ("x-getrix-token", token_string(token)),
            ]),
            "UUID": extract_id,
            "CustomOutputName": "Getrix Result",
        }),
        # CRITICAL: Get Contents returns a file; convert to Dictionary first,
        # otherwise Get Value for download/error returns empty (hostname error).
        act("is.workflow.actions.detect.dictionary", {
            "WFInput": attachment(action_output(extract_id, "Getrix Result")),
            "UUID": dict_id,
            "CustomOutputName": "Getrix Dictionary",
        }),
        act("is.workflow.actions.getvalueforkey", {
            "WFInput": attachment(action_output(dict_id, "Getrix Dictionary")),
            "WFDictionaryKey": "error",
            "WFGetDictionaryValueType": "Value",
            "UUID": error_id,
            "CustomOutputName": "Error",
        }),
        set_var("Error", error_id, "Error"),
        # Quality menu (Worker maps each to closest available format;
        # single-quality platforms return the same file for every video choice)
        act("is.workflow.actions.choosefrommenu", {
            "GroupingIdentifier": menu_id,
            "WFControlFlowMode": 0,
            "WFMenuPrompt": "Quality",
            "WFMenuItems": ["Best", "1080p", "720p", "480p", "Audio only"],
        }),
        act("is.workflow.actions.choosefrommenu", {
            "GroupingIdentifier": menu_id,
            "WFControlFlowMode": 1,
            "WFMenuItemTitle": "Best",
        }),
        act("is.workflow.actions.getvalueforkey", {
            "WFInput": attachment(action_output(dict_id, "Getrix Dictionary")),
            "WFDictionaryKey": "download_best",
            "WFGetDictionaryValueType": "Value",
            "UUID": download_best_id,
            "CustomOutputName": "Selected Link",
        }),
        set_var("Download Link", download_best_id, "Selected Link"),
        act("is.workflow.actions.choosefrommenu", {
            "GroupingIdentifier": menu_id,
            "WFControlFlowMode": 1,
            "WFMenuItemTitle": "1080p",
        }),
        act("is.workflow.actions.getvalueforkey", {
            "WFInput": attachment(action_output(dict_id, "Getrix Dictionary")),
            "WFDictionaryKey": "download_1080",
            "WFGetDictionaryValueType": "Value",
            "UUID": download_1080_id,
            "CustomOutputName": "Selected Link",
        }),
        set_var("Download Link", download_1080_id, "Selected Link"),
        act("is.workflow.actions.choosefrommenu", {
            "GroupingIdentifier": menu_id,
            "WFControlFlowMode": 1,
            "WFMenuItemTitle": "720p",
        }),
        act("is.workflow.actions.getvalueforkey", {
            "WFInput": attachment(action_output(dict_id, "Getrix Dictionary")),
            "WFDictionaryKey": "download_720",
            "WFGetDictionaryValueType": "Value",
            "UUID": download_720_id,
            "CustomOutputName": "Selected Link",
        }),
        set_var("Download Link", download_720_id, "Selected Link"),
        act("is.workflow.actions.choosefrommenu", {
            "GroupingIdentifier": menu_id,
            "WFControlFlowMode": 1,
            "WFMenuItemTitle": "480p",
        }),
        act("is.workflow.actions.getvalueforkey", {
            "WFInput": attachment(action_output(dict_id, "Getrix Dictionary")),
            "WFDictionaryKey": "download_480",
            "WFGetDictionaryValueType": "Value",
            "UUID": download_480_id,
            "CustomOutputName": "Selected Link",
        }),
        set_var("Download Link", download_480_id, "Selected Link"),
        act("is.workflow.actions.choosefrommenu", {
            "GroupingIdentifier": menu_id,
            "WFControlFlowMode": 1,
            "WFMenuItemTitle": "Audio only",
        }),
        act("is.workflow.actions.getvalueforkey", {
            "WFInput": attachment(action_output(dict_id, "Getrix Dictionary")),
            "WFDictionaryKey": "download_audio",
            "WFGetDictionaryValueType": "Value",
            "UUID": download_audio_id,
            "CustomOutputName": "Selected Link",
        }),
        set_var("Download Link", download_audio_id, "Selected Link"),
        act("is.workflow.actions.getvalueforkey", {
            "WFInput": attachment(action_output(dict_id, "Getrix Dictionary")),
            "WFDictionaryKey": "error_audio",
            "WFGetDictionaryValueType": "Value",
            "UUID": audio_error_id,
            "CustomOutputName": "Audio Error",
        }),
        set_var("Error", audio_error_id, "Audio Error"),
        act("is.workflow.actions.choosefrommenu", {
            "GroupingIdentifier": menu_id,
            "WFControlFlowMode": 2,
        }),
        # If Download Link has any value -> download + save; Otherwise -> alert
        act("is.workflow.actions.conditional", {
            "GroupingIdentifier": group_id,
            "WFControlFlowMode": 0,
            "WFInput": {"Type": "Variable", "Variable": attachment(named("Download Link"))},
            "WFCondition": 100,  # has any value
        }),
        # Real iPhone (older iOS than Revyl simulator): Download Link is
        # Text, and Get Contents rejects a Text variable in WFURL with
        # "Make sure to pass a valid URL". Convert explicitly:
        # Text -> URL action (WFURLContentItem) -> Get URLs from Input
        # -> Get Contents WFURL referencing that URL output.
        act("is.workflow.actions.url", {
            "WFURLActionURL": var_text(named("Download Link")),
            "UUID": url_id,
            "CustomOutputName": "Download URL",
        }),
        act("is.workflow.actions.detect.link", {
            "WFInput": var_text(action_output(url_id, "Download URL")),
            "UUID": link_id,
            "CustomOutputName": "URLs",
        }),
        act("is.workflow.actions.downloadurl", {
            "WFURL": var_text(action_output(link_id, "URLs")),
            "WFHTTPMethod": "GET",
            "UUID": file_id,
            "CustomOutputName": "Video",
        }),
        act("is.workflow.actions.savetocameraroll", {
            "WFInput": attachment(action_output(file_id, "Video")),
        }),
        act("is.workflow.actions.notification", {
            "WFNotificationActionTitle": "Getrix",
            "WFNotificationActionBody": "Saved to Photos",
            "WFNotificationActionSound": True,
        }),
        act("is.workflow.actions.conditional", {
            "GroupingIdentifier": group_id,
            "WFControlFlowMode": 1,
        }),
        act("is.workflow.actions.alert", {
            "WFAlertActionTitle": "Getrix",
            "WFAlertActionMessage": var_text(named("Error")),
            "WFAlertActionCancelButtonShown": False,
        }),
        act("is.workflow.actions.conditional", {
            "GroupingIdentifier": group_id,
            "WFControlFlowMode": 2,
        }),
    ]

    return {
        "WFWorkflowActions": actions,
        "WFWorkflowClientRelease": "17.0",
        "WFWorkflowClientVersion": "2302.0.4",
        "WFWorkflowHasOutputFallback": False,
        "WFWorkflowHasShortcutInputVariables": True,
        "WFWorkflowIcon": {
            "WFWorkflowIconStartColor": 4271458815,   # orange
            "WFWorkflowIconGlyphNumber": 59771,        # download glyph
        },
        "WFWorkflowImportQuestions": [],
        "WFWorkflowInputContentItemClasses": [
            "WFURLContentItem", "WFStringContentItem"],
        "WFWorkflowMinimumClientVersion": 900,
        "WFWorkflowMinimumClientVersionString": "900",
        "WFWorkflowName": "Getrix",
        "WFWorkflowNoInputBehavior": {
            "Name": "WFWorkflowNoInputBehaviorAskForInput",
            "Parameters": {"ItemClass": "WFStringContentItem"},
        },
        "WFWorkflowOutputContentItemClasses": [],
        "WFWorkflowTypes": ["ActionExtension"],
    }

if __name__ == "__main__":
    token = open(sys.argv[1]).read().strip()
    out = sys.argv[2]
    with open(out, "wb") as f:
        plistlib.dump(build(token), f, fmt=plistlib.FMT_XML)
    print("wrote", out)
