// A deterministic ACP subprocess for exercising the editor's permission round trip.
const readline = require("node:readline");
const assert = require("node:assert/strict");
const mode = process.argv[2];
const send = packet => console.log(JSON.stringify({jsonrpc: "2.0", ...packet}));
const sessionId = "fixture-session";
const update = body => send({method:"session/update",params:{sessionId,update:body}});
readline.createInterface({input:process.stdin}).on("line", line => {
    const msg = JSON.parse(line);
    assert.equal(msg.jsonrpc, "2.0");
    switch (msg.method) {
        case "initialize":
            assert.equal(msg.params.protocolVersion, 1);
            send({id:msg.id,result:{protocolVersion:1,agentCapabilities:{},authMethods:[]}});
            break;
        case "session/new":
            assert.equal(msg.params.cwd.replaceAll("\\","/"), process.cwd().replaceAll("\\","/"));
            if (mode === "auth") send({id:msg.id,error:{code:-32000,message:"Authentication required"}});
            else send({id:msg.id,result:{sessionId}});
            break;
        case "session/prompt":
            assert.equal(msg.params.sessionId,sessionId);
            update({sessionUpdate:"agent_message_chunk",content:{type:"text",text:"start "}});
            send({id:"permission-1",method:"session/request_permission",params:{sessionId,
                toolCall:{toolCallId:"call-1",title:"Edit combat.txt",rawInput:{path:"combat.txt"},
                    content:[{type:"diff",path:"combat.txt",oldText:"4",newText:"7"}]},
                options:[{optionId:"yes",kind:"allow_once",name:"Allow once"},
                         {optionId:"no",kind:"reject_once",name:"Deny once"}]}});
            break;
        case "session/cancel":
            process.exit(0);
        default: {
            assert.equal(msg.id,"permission-1");
            const outcome=msg.result.outcome;
            if(mode==="stop"){assert.equal(outcome.outcome,"cancelled");break;}
            assert.equal(outcome.outcome,"selected");
            assert.equal(outcome.optionId,mode);
            update({sessionUpdate:"agent_message_chunk",content:{type:"text",text:mode}});
            send({id:3,result:{stopReason:"end_turn"}});
        }
    }
});
